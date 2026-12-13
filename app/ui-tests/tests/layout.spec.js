// The mail layout: the list beside the reader (default) or above it, with a splitter.
import { test, expect, shoot } from '../support/fixtures.js';
import { messageList, openMessage, reader, row, waitForInbox } from '../support/ui.js';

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

test('the list goes above the reader and back', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /revised floor plan/);
  await expect(splitter(page)).toHaveCount(0);
  let list = await listPane(page).boundingBox();
  let message = await reader(page).boundingBox();
  expect(list.x + list.width).toBeLessThanOrEqual(message.x + 1);
  const twoLines = await row(page, /revised floor plan/).boundingBox();
  await shoot(page, 'layout-columns');

  await chooseLayout(page, 'List above message');
  expect(app.bridge.callsOf('set_general_settings').at(-1).args.settings.mail_layout).toBe('stacked');
  await expect(splitter(page)).toBeVisible();
  await openMessage(page, /revised floor plan/);
  list = await listPane(page).boundingBox();
  message = await reader(page).boundingBox();
  expect(list.y + list.height).toBeLessThanOrEqual(message.y + 1);
  expect(Math.abs(list.x - message.x)).toBeLessThanOrEqual(1);
  expect(Math.abs(list.width - message.width)).toBeLessThanOrEqual(1);
  // One line per message, under column headers, as wide as the reader.
  const oneLine = await row(page, /revised floor plan/).boundingBox();
  expect(oneLine.height).toBeLessThan(twoLines.height);
  expect(oneLine.width).toBeGreaterThan(twoLines.width);
  await expect(messageList(page).getByRole('columnheader')).toHaveText(['From', 'Subject', 'Date']);
  await shoot(page, 'layout-stacked');

  await chooseLayout(page, 'Columns');
  expect(app.bridge.callsOf('set_general_settings').at(-1).args.settings.mail_layout).toBe('columns');
  await expect(splitter(page)).toHaveCount(0);
  await expect(messageList(page).getByRole('columnheader')).toHaveCount(0);
  list = await listPane(page).boundingBox();
  message = await reader(page).boundingBox();
  expect(list.x + list.width).toBeLessThanOrEqual(message.x + 1);
});

test('stacked: selection and j/k move through the one-line rows', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await chooseLayout(page, 'List above message');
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
  await row(page, /site meeting moved/).getByRole('gridcell').first().click({ modifiers: ['ControlOrMeta'] });
  await expect(messageList(page).locator('[role=row][aria-selected=true]')).toHaveCount(1);
});

test('stacked: the splitter height and the layout survive a reload', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await chooseLayout(page, 'List above message');
  const before = await listPane(page).boundingBox();
  const bar = await splitter(page).boundingBox();
  await page.mouse.move(bar.x + bar.width / 2, bar.y + bar.height / 2);
  await page.mouse.down();
  await page.mouse.move(bar.x + bar.width / 2, bar.y + 80, { steps: 4 });
  await page.mouse.up();
  const savedHeight = () => app.bridge.callsOf('set_general_settings').at(-1).args.settings.stacked_list_height;
  await expect.poll(() => Math.abs((savedHeight() ?? 0) - before.height - 80)).toBeLessThanOrEqual(1);
  const dragged = await listPane(page).boundingBox();
  expect(Math.abs(dragged.height - before.height - 80)).toBeLessThanOrEqual(1);

  // The arrow keys move it too, without moving the selection.
  await splitter(page).focus();
  await page.keyboard.press('ArrowUp');
  await expect.poll(async () => (await listPane(page).boundingBox()).height).toBeCloseTo(dragged.height - 16, 0);
  await expect(heading(page)).toHaveText('No message selected');

  // Dragged far down, the reader keeps its minimum.
  const moved = await splitter(page).boundingBox();
  await page.mouse.move(moved.x + 40, moved.y);
  await page.mouse.down();
  await page.mouse.move(moved.x + 40, 2000, { steps: 4 });
  await page.mouse.up();
  await expect.poll(async () => (await reader(page).boundingBox()).height).toBeGreaterThanOrEqual(199);
  await page.keyboard.press('Home');
  const saved = await listPane(page).boundingBox();
  expect(Math.round(saved.height)).toBe(200);

  await page.reload();
  await waitForInbox(page);
  await expect(splitter(page)).toBeVisible();
  const reloaded = await listPane(page).boundingBox();
  expect(Math.abs(reloaded.height - saved.height)).toBeLessThanOrEqual(1);
  // A smaller window keeps both panes usable.
  await page.setViewportSize({ width: 900, height: 480 });
  const small = await reader(page).boundingBox();
  expect(small.height).toBeGreaterThanOrEqual(199);
  await shoot(page, 'layout-stacked-small');
});
