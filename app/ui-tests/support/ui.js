// Page helpers shared by the flows: how to reach things in the UI. Keep selectors here when
// more than one test needs them, so a UI change is fixed in one place.
import { writeFileSync, mkdirSync } from 'node:fs';
import { join } from 'node:path';
import { expect } from '@playwright/test';
import { outputDir } from './paths.js';

/** Writes the page's accessibility tree to output/aria/<name>.txt (for writing tests). */
export async function snap(page, name) {
  const dir = join(outputDir, 'aria');
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, `${name}.txt`), await page.locator('body').ariaSnapshot());
}

export const sidebar = (page) => page.getByRole('navigation', { name: 'Accounts and mailboxes' });
export const messageList = (page) => page.getByRole('grid', { name: 'Messages' });
export const reader = (page) => page.getByRole('region', { name: 'Message', exact: true });

/** The row of the message whose text matches `subject`. */
export const row = (page, subject) => messageList(page).getByRole('row', { name: subject });

/**
 * The first cell of a list row that is not its unread or flag toggle (a click there would mark
 * the message, not select it): the sender above the reader, the whole row beside it.
 */
export const textCell = (rowLocator) => rowLocator.locator('[role="gridcell"]:not(.mark-toggle)').first();

/** Waits for the demo inbox to be listed. */
export async function waitForInbox(page) {
  await expect(row(page, /revised floor plan/)).toBeVisible({ timeout: 30_000 });
}

/** Opens the message with `subject` in the reader. */
export async function openMessage(page, subject) {
  await textCell(row(page, subject)).click();
  await expect(reader(page).getByRole('heading', { level: 2 })).toContainText(subject);
}

/** A mailbox button of account `account` (its header button names the account). */
export function mailbox(page, account, name) {
  const header = sidebar(page).getByRole('button', { name: new RegExp(`${account}$`) });
  return header.locator('xpath=following-sibling::ul[1]').getByRole('button', { name });
}

/** The visible toast (status notices in the corner) with `text`. */
export const toast = (page, text) => page.getByRole('status').filter({ hasText: text }).first();

/** The open modal dialog. */
export const dialog = (page) => page.locator('dialog[open]');

/** The intro, open by itself at the first start (no account yet) or from Help → Intro tour. */
export const intro = (page) => page.locator('dialog.intro-dialog[open]');

/** Skips the intro that opens at the first start. */
export async function skipIntro(page) {
  await expect(intro(page)).toBeVisible({ timeout: 30_000 });
  await intro(page).getByRole('button', { name: 'Skip' }).click();
  await expect(intro(page)).toBeHidden();
}

/** The sidebar footer. */
export const footer = (page) => sidebar(page).locator('footer');

/** Checks that the open dialog keeps Tab focus inside and closes with Escape. */
export async function expectFocusTrapAndEscape(page) {
  const open = dialog(page);
  await expect(open).toBeVisible();
  for (let i = 0; i < 25; i += 1) {
    await page.keyboard.press('Tab');
    const inside = await open.evaluate((element) => element.contains(document.activeElement));
    expect(inside, `focus left the dialog after ${i + 1} Tab presses`).toBe(true);
  }
  await page.keyboard.press('Escape');
  await expect(open).toBeHidden();
}
