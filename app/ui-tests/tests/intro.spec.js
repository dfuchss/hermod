// The intro of the first start: add an account, make Hermod the mail app, the main shortcuts.
// It opens by itself only while there is no account and it was never finished or skipped.
import { test, expect, shoot } from '../support/fixtures.js';
import { dialog, intro } from '../support/ui.js';

test.use({ view: 'welcome' });

/** Whether the app saved the intro as done (undefined: no preferences saved yet). */
function savedIntroDone(bridge) {
  const saved = bridge.callsOf('set_general_settings');
  return saved.length ? saved.at(-1).args.settings.intro === 'done' : undefined;
}

test('the intro walks through account, mail app and shortcuts', async ({ app }) => {
  const page = app.main;
  const wizard = intro(page);
  await expect(wizard.getByRole('heading', { name: 'Add your mail account' })).toBeVisible({ timeout: 30_000 });
  await expect(wizard.getByRole('img', { name: 'Step 1 of 3' })).toBeVisible();
  await shoot(page, 'intro-account');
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

  // Add account steps aside for the add-account dialog and goes on when it closes.
  await wizard.getByRole('button', { name: 'Add account' }).click();
  const form = dialog(page);
  await expect(form.getByLabel('Email address').first()).toBeVisible();
  await expect(page.locator('dialog[open]')).toHaveCount(1);
  await page.keyboard.press('Escape');
  await expect(wizard.getByRole('heading', { name: 'Open mail links in Hermod' })).toBeVisible();
  await expect(wizard.getByRole('list')).toBeVisible();
  await shoot(page, 'intro-mail-app');

  await wizard.getByRole('button', { name: 'Back' }).click();
  await expect(wizard.getByRole('heading', { name: 'Add your mail account' })).toBeVisible();
  await wizard.getByRole('button', { name: 'Next' }).click();
  await wizard.getByRole('button', { name: 'Next' }).click();
  await expect(wizard.getByRole('heading', { name: 'Work from the keyboard' })).toBeVisible();
  await expect(wizard.getByRole('button', { name: 'Skip' })).toHaveCount(0);
  await shoot(page, 'intro-shortcuts');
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
