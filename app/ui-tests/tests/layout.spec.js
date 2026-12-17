// The mail layout: the list above the reader (default), with a splitter, or beside it.
import { test, expect, shoot } from '../support/fixtures.js';
import { messageList, openMessage, reader, row, textCell, waitForInbox } from '../support/ui.js';

const listPane = (page) => page.getByRole('region', { name: 'Message list' });
const splitter = (page) => page.getByRole('separator', { name: 'Message list height' });
const heading = (page) => reader(page).getByRole('heading', { level: 2 });

/** Chooses `name` for Mail layout in Settings → General and goes back to the mail. */
async function chooseLayout(page, name) {
  await page.keyboard.press('ControlOrMeta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await expect(settings).toBeVisible();
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'General' }).click();
  const choice = settings.getByRole('button', { name, exact: true });
  await choice.click();
  await expect(choice).toHaveAttribute('aria-pressed', 'true');
  await settings.getByRole('button', { name: 'Close settings' }).click();
  await waitForInbox(page);
}

test('the list is above the reader by default; Columns puts it beside and back', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /revised floor plan/);
  await expect(splitter(page)).toBeVisible();
  let list = await listPane(page).boundingBox();
  let message = await reader(page).boundingBox();
  expect(list.y + list.height).toBeLessThanOrEqual(message.y + 1);
  expect(Math.abs(list.x - message.x)).toBeLessThanOrEqual(1);
  expect(Math.abs(list.width - message.width)).toBeLessThanOrEqual(1);
  // The wide reader has one bar: the subject at the left, the actions beside it.
  let subject = await heading(page).boundingBox();
  let actions = await reader(page).getByRole('toolbar', { name: 'Message actions' }).boundingBox();
  expect(actions.x).toBeGreaterThan(subject.x + subject.width - 1);
  expect(actions.y).toBeLessThan(subject.y + subject.height);
  // One line per message, under column headers, as wide as the reader.
  const oneLine = await row(page, /revised floor plan/).boundingBox();
  expect(oneLine.width).toBeGreaterThan(message.width / 2);
  // Every cell has its header, as in classic clients: the marks' headers are named, not
  // labelled.
  const names = ['Unread', 'Flagged', 'From', 'Subject', 'Attachments', 'Answered', 'Date'];
  const columnHeaders = messageList(page).getByRole('columnheader');
  await expect(columnHeaders).toHaveCount(names.length);
  for (const [at, name] of names.entries()) {
    await expect(columnHeaders.nth(at)).toHaveAccessibleName(name);
  }
  await expect(row(page, /revised floor plan/).getByRole('gridcell')).toHaveCount(names.length);
  await expect(row(page, /site meeting moved/).getByRole('gridcell')).toHaveCount(names.length);
  // Nothing moves under the pointer: no actions appear over the marks or the date (a faint
  // flag only shows where a click flags).
  const marks = row(page, /revised floor plan/).getByRole('gridcell').nth(4);
  const flag = row(page, /revised floor plan/).getByRole('gridcell').nth(1);
  const before = [await marks.boundingBox(), await flag.boundingBox()];
  await row(page, /revised floor plan/).hover();
  expect([await marks.boundingBox(), await flag.boundingBox()]).toEqual(before);
  await expect(row(page, /revised floor plan/).getByRole('button')).toHaveCount(0);
  await shoot(page, 'layout-stacked');
  // Nobody chose: Settings shows the default as pressed, and nothing was saved.
  expect(app.bridge.callsOf('set_mail_layout')).toHaveLength(0);

  await chooseLayout(page, 'Columns');
  expect(app.bridge.callsOf('set_mail_layout').at(-1).args.layout).toBe('columns');
  await expect(splitter(page)).toHaveCount(0);
  await expect(messageList(page).getByRole('columnheader')).toHaveCount(0);
  await openMessage(page, /revised floor plan/);
  list = await listPane(page).boundingBox();
  message = await reader(page).boundingBox();
  expect(list.x + list.width).toBeLessThanOrEqual(message.x + 1);
  // The narrower reader puts the actions in a row of their own under the subject.
  subject = await heading(page).boundingBox();
  actions = await reader(page).getByRole('toolbar', { name: 'Message actions' }).boundingBox();
  expect(actions.y).toBeGreaterThanOrEqual(subject.y + subject.height - 1);
  const twoLines = await row(page, /revised floor plan/).boundingBox();
  expect(oneLine.height).toBeLessThan(twoLines.height);
  expect(oneLine.width).toBeGreaterThan(twoLines.width);
  await shoot(page, 'layout-columns');

  await chooseLayout(page, 'List above message');
  expect(app.bridge.callsOf('set_mail_layout').at(-1).args.layout).toBe('stacked');
  await expect(splitter(page)).toBeVisible();
});

test('stacked: selection and j/k move through the one-line rows', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await expect(splitter(page)).toBeVisible();
  await expect(heading(page)).toHaveText('No message selected');
  await shoot(page, 'layout-stacked-empty');
  await openMessage(page, /revised floor plan/);
  await expect(row(page, /revised floor plan/)).toHaveAttribute('aria-selected', 'true');
  await page.keyboard.press('j');
  await expect(heading(page)).toHaveText(/site meeting moved/);
  await expect(row(page, /site meeting moved/)).toHaveAttribute('aria-selected', 'true');
  await page.keyboard.press('ArrowDown');
  await expect(heading(page)).toHaveText(/client presentation/);
  await page.keyboard.press('k');
  await expect(heading(page)).toHaveText(/site meeting moved/);
  // Shift extends the selection: the reader sums up both.
  await page.keyboard.press('Shift+J');
  await expect(messageList(page).locator('[role=row][aria-selected=true]')).toHaveCount(2);
  // Cmd/Ctrl-click toggles one off again.
  await textCell(row(page, /site meeting moved/)).click({ modifiers: ['ControlOrMeta'] });
  await expect(messageList(page).locator('[role=row][aria-selected=true]')).toHaveCount(1);
});

test('stacked: the splitter height and the layout survive a reload', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const saves = () => app.bridge.callsOf('set_mail_layout');
  const savedHeight = () => saves().at(-1).args.listHeight;
  const before = await listPane(page).boundingBox();
  const bar = await splitter(page).boundingBox();
  const middle = { x: bar.x + bar.width / 2, y: bar.y + bar.height / 2 };

  // A click without a move fixes no height.
  const afterLayout = saves().length;
  await page.mouse.click(middle.x, middle.y);
  await page.waitForTimeout(600);
  expect(saves().length).toBe(afterLayout);

  await page.mouse.move(middle.x, middle.y);
  await page.mouse.down();
  await page.mouse.move(middle.x, middle.y + 80, { steps: 4 });
  await page.mouse.up();
  await expect.poll(() => saves().length).toBe(afterLayout + 1);
  expect(Math.abs(savedHeight() - before.height - 80)).toBeLessThanOrEqual(1);
  const dragged = await listPane(page).boundingBox();
  expect(Math.abs(dragged.height - before.height - 80)).toBeLessThanOrEqual(1);

  // The arrow keys move it at once and save once they rest, without moving the selection.
  await splitter(page).focus();
  for (let i = 0; i < 3; i += 1) await page.keyboard.press('ArrowUp');
  await expect.poll(async () => (await listPane(page).boundingBox()).height).toBeCloseTo(dragged.height - 48, 0);
  await expect.poll(() => saves().length).toBe(afterLayout + 2);
  await page.waitForTimeout(600);
  expect(saves().length).toBe(afterLayout + 2);
  expect(Math.abs(savedHeight() - (dragged.height - 48))).toBeLessThanOrEqual(1);
  await expect(heading(page)).toHaveText('No message selected');

  // A double click goes back to the default share with one write.
  await page.mouse.dblclick(middle.x, (await splitter(page).boundingBox()).y + 0.5);
  await expect.poll(() => savedHeight()).toBeNull();
  await page.waitForTimeout(600);
  expect(saves().length).toBe(afterLayout + 3);
  expect(Math.abs((await listPane(page).boundingBox()).height - before.height)).toBeLessThanOrEqual(1);

  // Dragged far down, the reader keeps its minimum.
  const moved = await splitter(page).boundingBox();
  await page.mouse.move(moved.x + 40, moved.y);
  await page.mouse.down();
  await page.mouse.move(moved.x + 40, 2000, { steps: 4 });
  await page.mouse.up();
  await expect.poll(async () => (await reader(page).boundingBox()).height).toBeGreaterThanOrEqual(199);
  await splitter(page).focus();
  await page.keyboard.press('Home');
  await expect.poll(async () => Math.round((await listPane(page).boundingBox()).height)).toBe(200);
  await expect.poll(() => savedHeight()).toBe(200);

  // At the least height, a taller header (the bulk bar) scrolls on its own: two rows stay
  // under the column headers, and nothing reaches over the splitter.
  await openMessage(page, /revised floor plan/);
  await page.keyboard.press('Shift+J');
  await page.keyboard.press('Shift+J');
  await expect(page.getByRole('toolbar', { name: 'Actions for the selected messages' })).toBeVisible();
  const grid = await messageList(page).boundingBox();
  const line = await splitter(page).boundingBox();
  expect(grid.height).toBeGreaterThanOrEqual(2 * 36 + 28);
  expect(grid.y + grid.height).toBeLessThanOrEqual(line.y + 1);
  await page.keyboard.press('Escape');

  await page.reload();
  await waitForInbox(page);
  await expect(splitter(page)).toBeVisible();
  const reloaded = await listPane(page).boundingBox();
  expect(Math.round(reloaded.height)).toBe(200);
  // A smaller window keeps both panes usable.
  await page.setViewportSize({ width: 900, height: 480 });
  const small = await reader(page).boundingBox();
  expect(small.height).toBeGreaterThanOrEqual(199);
  await shoot(page, 'layout-stacked-small');
});
