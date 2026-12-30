// The intro of the first start: add an account, make Hermod the mail app, the main shortcuts.
// It opens by itself only while there is no account and it was never finished or skipped; the
// welcome page and Help open it again.
import { test, expect, shoot } from '../support/fixtures.js';
import { dialog, intro, sidebar, waitForInbox } from '../support/ui.js';

test.use({ view: 'welcome' });

/** Whether the app saved the intro as done (undefined: no preferences saved yet). */
function savedIntroDone(bridge) {
  const saved = bridge.callsOf('set_general_settings');
  return saved.length ? saved.at(-1).args.settings.intro === 'done' : undefined;
}

/** The intro's height, without its opening animation's scale. */
const heightOf = (wizard) => wizard.evaluate((element) => element.offsetHeight);

test('the intro walks through account, mail app and shortcuts', async ({ app }) => {
  const page = app.main;
  const wizard = intro(page);
  await expect(wizard.getByRole('heading', { name: 'Add your mail account' })).toBeVisible({ timeout: 30_000 });
  await expect(wizard.getByRole('img', { name: 'Step 1 of 3' })).toBeVisible();
  await shoot(page, 'intro-account');
  const height = await heightOf(wizard);
  // Skip's text lines up with the step's left edge, the buttons sit at the bottom.
  const textLeft = await wizard.getByRole('button', { name: 'Skip' }).evaluate((button) => {
    const range = document.createRange();
    range.selectNodeContents(button);
    return range.getBoundingClientRect().left;
  });
  const heading = await wizard.getByRole('heading', { name: 'Add your mail account' }).boundingBox();
  expect(Math.abs(textLeft - heading.x)).toBeLessThan(2);
  const next = await wizard.getByRole('button', { name: 'Next' }).boundingBox();
  const frame = await wizard.boundingBox();
  expect(frame.y + frame.height - (next.y + next.height)).toBeLessThan(40);

  // Without an account, adding one is what Enter does: not Next.
  const add = wizard.getByRole('button', { name: 'Add account' });
  const forward = wizard.getByRole('button', { name: 'Next' });
  await expect(add).toBeFocused();
  await expect(add).toHaveClass(/primary/);
  await expect(forward).not.toHaveClass(/primary/);

  // Add account steps aside for the add-account dialog and goes on when it closes.
  await page.keyboard.press('Enter');
  const form = dialog(page);
  await expect(form.getByLabel('Email address').first()).toBeVisible();
  await expect(page.locator('dialog[open]')).toHaveCount(1);
  await page.keyboard.press('Escape');
  await expect(wizard.getByRole('heading', { name: 'Open mail links in Hermod' })).toBeVisible();
  // The demo's sample state: in the app menu, not yet the default.
  await expect(wizard.getByText('Hermod can open mail links, but is not the default yet.')).toBeVisible();
  await expect(wizard.getByRole('button', { name: 'Set as default' })).toBeEnabled();
  await shoot(page, 'intro-mail-app');
  // Every step is as tall as the first: the dialog does not jump.
  expect(await heightOf(wizard)).toBe(height);

  await wizard.getByRole('button', { name: 'Back' }).click();
  await expect(wizard.getByRole('heading', { name: 'Add your mail account' })).toBeVisible();
  await expect(add).toBeFocused();
  await forward.click();
  await expect(forward).toBeFocused();
  await expect(forward).toHaveClass(/primary/);
  await forward.click();
  await expect(wizard.getByRole('heading', { name: 'Work from the keyboard' })).toBeVisible();
  await expect(wizard.getByRole('button', { name: 'Skip' })).toHaveCount(0);
  await expect(wizard).toContainText('Once you have an account');
  await expect(wizard.getByRole('button', { name: 'Done' })).toBeFocused();
  await shoot(page, 'intro-shortcuts');
  expect(await heightOf(wizard)).toBe(height);
  // Tab goes round the buttons shown, never to those of the other steps.
  await page.keyboard.press('Tab');
  await expect(wizard.getByRole('button', { name: 'Back' })).toBeFocused();
  await page.keyboard.press('Tab');
  await expect(wizard.getByRole('button', { name: 'Done' })).toBeFocused();
  expect(savedIntroDone(app.bridge)).toBeUndefined();
  await wizard.getByRole('button', { name: 'Done' }).click();
  await expect(wizard).toBeHidden();
  await expect.poll(() => savedIntroDone(app.bridge)).toBe(true);
  await expect(page.getByRole('heading', { name: 'Welcome to Hermod' })).toBeVisible();
});

test('a skipped intro stays closed at the next start', async ({ app }) => {
  const page = app.main;
  await expect(intro(page)).toBeVisible({ timeout: 30_000 });
  await page.keyboard.press('Escape');
  await expect(intro(page)).toBeHidden();
  await expect.poll(() => savedIntroDone(app.bridge)).toBe(true);

  await page.reload();
  await expect(page.getByRole('heading', { name: 'Welcome to Hermod' })).toBeVisible({ timeout: 30_000 });
  // The preferences are read by now: the intro did not come back.
  await expect.poll(() => app.bridge.callsOf('general_settings').length).toBeGreaterThanOrEqual(2);
  await page.waitForTimeout(500);
  await expect(intro(page)).toBeHidden();
});

test('the welcome page offers the tour again', async ({ app }) => {
  const page = app.main;
  await expect(intro(page)).toBeVisible({ timeout: 30_000 });
  await page.keyboard.press('Escape');
  await expect(intro(page)).toBeHidden();
  await shoot(page, 'welcome');
  await page.getByRole('button', { name: 'Take the intro tour' }).click();
  await expect(intro(page).getByRole('img', { name: 'Step 1 of 3' })).toBeVisible();
  await expect(intro(page).getByRole('button', { name: 'Add account' })).toBeFocused();
});

test.describe('with an account', () => {
  test.use({ view: 'none' });

  test('Next leads the first step of the tour opened from Help', async ({ app }) => {
    const page = app.main;
    await waitForInbox(page);
    await sidebar(page).getByRole('button', { name: /^Help/ }).click();
    await page.getByRole('menuitem', { name: 'Intro tour' }).click();
    const wizard = intro(page);
    await expect(wizard.getByRole('button', { name: 'Next' })).toBeFocused();
    await expect(wizard.getByRole('button', { name: 'Next' })).toHaveClass(/primary/);
    await expect(wizard.getByRole('button', { name: 'Add another account' })).not.toHaveClass(/primary/);
  });
});
