// Collapsing a folder with folders inside: its children go, it shows their unread mail, and
// the state survives a reload.
import { test, expect } from '../support/fixtures.js';
import { mailbox, waitForInbox } from '../support/ui.js';

/** The unread count in a mailbox button (0 without a badge). */
async function unread(button) {
  const pill = button.locator('.pill');
  return (await pill.count()) === 0 ? 0 : Number(await pill.first().innerText());
}

test('a folder collapses to its unread total, by chevron and arrow keys, and stays so', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const projects = mailbox(page, 'Work', 'Projects');
  const atlas = mailbox(page, 'Work', 'Atlas');
  const harbor = mailbox(page, 'Work', 'Harbor');
  await expect(atlas).toBeVisible();
  await expect(projects).toHaveAttribute('aria-expanded', 'true');
  const inside = (await unread(atlas)) + (await unread(harbor)) + (await unread(projects));

  // The chevron collapses without choosing the folder.
  await projects.locator('.twisty').click();
  await expect(atlas).toHaveCount(0);
  await expect(harbor).toHaveCount(0);
  await expect(projects).toHaveAttribute('aria-expanded', 'false');
  await expect(projects).not.toHaveAttribute('aria-current', 'page');
  expect(await unread(projects)).toBe(inside);

  // It stays collapsed after a reload.
  await page.reload();
  await waitForInbox(page);
  await expect(mailbox(page, 'Work', 'Projects')).toHaveAttribute('aria-expanded', 'false');
  await expect(mailbox(page, 'Work', 'Atlas')).toHaveCount(0);

  // Right arrow expands, left arrow collapses again.
  const again = mailbox(page, 'Work', 'Projects');
  await again.focus();
  await page.keyboard.press('ArrowRight');
  await expect(mailbox(page, 'Work', 'Atlas')).toBeVisible();
  await expect(again).toHaveAttribute('aria-expanded', 'true');
  await page.keyboard.press('ArrowLeft');
  await expect(mailbox(page, 'Work', 'Atlas')).toHaveCount(0);
  await again.locator('.twisty').click();
  await expect(mailbox(page, 'Work', 'Atlas')).toBeVisible();
});
