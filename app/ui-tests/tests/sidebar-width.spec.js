// The sidebar's width: dragged by its right edge, moved with the arrow keys, reset by a
// double click, kept across a reload, and clamped so the list and the reader keep their room.
import { test, expect } from '../support/fixtures.js';
import { reader, waitForInbox } from '../support/ui.js';

const splitter = (page) => page.getByRole('separator', { name: 'Sidebar width' });
const sidebar = (page) => page.getByRole('navigation', { name: 'Accounts and mailboxes' });
const width = async (page) => Math.round((await sidebar(page).boundingBox()).width);

test('the sidebar width is dragged, keyed, reset and survives a reload', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const saves = () => app.bridge.callsOf('set_mail_layout');
  const savedWidth = () => saves().at(-1).args.sidebarWidth;
  const initial = await width(page);
  await expect(splitter(page)).toHaveAttribute('aria-orientation', 'vertical');
  await expect(splitter(page)).toHaveAttribute('aria-valuenow', String(initial));
  await expect(splitter(page)).toHaveAttribute('aria-valuemin', '160');

  const bar = await splitter(page).boundingBox();
  const middle = { x: bar.x + bar.width / 2, y: bar.y + bar.height / 2 };

  // A click without a move fixes no width.
  const before = saves().length;
  await page.mouse.click(middle.x, middle.y);
  await page.waitForTimeout(600);
  expect(saves().length).toBe(before);

  // Dragging moves the edge and saves once, when let go.
  await page.mouse.move(middle.x, middle.y);
  await page.mouse.down();
  await page.mouse.move(middle.x + 60, middle.y, { steps: 4 });
  await page.mouse.up();
  await expect.poll(() => saves().length).toBe(before + 1);
  expect(Math.abs(savedWidth() - (initial + 60))).toBeLessThanOrEqual(1);
  expect(Math.abs((await width(page)) - (initial + 60))).toBeLessThanOrEqual(1);
  const dragged = await width(page);

  // The arrow keys move it at once and save once they rest.
  await splitter(page).focus();
  for (let i = 0; i < 3; i += 1) await page.keyboard.press('ArrowLeft');
  await expect.poll(() => width(page)).toBe(dragged - 48);
  await expect.poll(() => saves().length).toBe(before + 2);
  await page.waitForTimeout(600);
  expect(saves().length).toBe(before + 2);
  expect(savedWidth()).toBe(dragged - 48);

  // The limits: dragged far out, the list and the reader keep their room; far in, the minimum.
  await page.keyboard.press('Home');
  await expect.poll(() => width(page)).toBe(160);
  await page.keyboard.press('End');
  await expect.poll(() => width(page)).toBeLessThanOrEqual(480);
  expect((await reader(page).boundingBox()).width).toBeGreaterThanOrEqual(319);
  await page.keyboard.press('Home');
  await expect.poll(() => savedWidth()).toBe(160);

  // A reload keeps the width.
  await page.reload();
  await waitForInbox(page);
  expect(await width(page)).toBe(160);

  // A double click gives back the default width with one write.
  const writes = saves().length;
  const edge = await splitter(page).boundingBox();
  await page.mouse.dblclick(edge.x + edge.width / 2, edge.y + edge.height / 2);
  await expect.poll(() => savedWidth()).toBeNull();
  await page.waitForTimeout(600);
  expect(saves().length).toBe(writes + 1);
  expect(await width(page)).toBe(initial);

  // A small window keeps every pane usable, however wide the sidebar was asked to be.
  await splitter(page).focus();
  await page.keyboard.press('End');
  await page.setViewportSize({ width: 800, height: 600 });
  await expect.poll(async () => (await reader(page).boundingBox()).width).toBeGreaterThanOrEqual(319);
});
