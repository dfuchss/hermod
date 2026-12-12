// The sidebar footer: one screen at a time (mail, calendar, contacts, settings), the Help menu
// with About, and tooltips that stay inside the window.
import { test, expect, shoot } from '../support/fixtures.js';
import { dialog, footer, intro, mailbox, messageList, openMessage, reader, sidebar, waitForInbox } from '../support/ui.js';

const settings = (page) => page.getByRole('region', { name: 'Settings' });
const calendar = (page) => page.getByRole('region', { name: 'Calendar' });
const contacts = (page) => page.getByRole('region', { name: 'Contacts' });

/** Opens the settings from the footer's gear. */
async function openSettings(page) {
  await footer(page).getByRole('button', { name: 'Settings', exact: true }).click();
  await expect(settings(page)).toBeVisible();
}

test('the footer: sync, switches, help and settings', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const bar = footer(page);
  for (const name of ['Sync now', 'Mail', 'Calendar', 'Contacts', 'Help', 'Settings']) {
    await expect(bar.getByRole('button', { name, exact: true })).toBeVisible();
  }
  // Moved out of the footer: the add-account dialog is in Settings → Accounts, the mailto
  // steps in Settings → General, the shortcuts in Help.
  for (const name of ['Add account', 'Default mail app', 'Keyboard shortcuts']) {
    await expect(bar.getByRole('button', { name, exact: true })).toHaveCount(0);
  }
  await expect(bar.getByRole('button', { name: 'Mail', exact: true })).toHaveAttribute('aria-current', 'page');
  await page.mouse.move(1, 1);
  await shoot(page, 'footer', bar);
  await shoot(page, 'footer-window');

  await openSettings(page);
  await expect(settings(page).getByText('Use Hermod for mailto: links')).toBeVisible();
  await expect(bar.getByRole('button', { name: 'Mail', exact: true })).not.toHaveAttribute('aria-current', 'page');
  await settings(page).getByRole('button', { name: 'Accounts', exact: true }).click();
  await expect(settings(page).getByRole('button', { name: 'Add account' })).toBeVisible();
});

test('with Settings open, a folder, Calendar or Contacts closes them', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const bar = footer(page);

  await mailbox(page, 'Work', 'Projects').click();
  await openSettings(page);
  await mailbox(page, 'Work', /^Inbox/).click();
  await expect(settings(page)).toBeHidden();
  await expect(messageList(page)).toBeVisible();
  await expect(page.locator('.list-title h1')).toHaveText('Inbox');

  await openSettings(page);
  await bar.getByRole('button', { name: 'Calendar', exact: true }).click();
  await expect(settings(page)).toBeHidden();
  await expect(calendar(page)).toBeVisible();

  await openSettings(page);
  await bar.getByRole('button', { name: 'Contacts', exact: true }).click();
  await expect(settings(page)).toBeHidden();
  await expect(contacts(page)).toBeVisible();

  // By key too, and the gear and Escape close the settings back to the screen before.
  await openSettings(page);
  await page.keyboard.press('a');
  await expect(settings(page)).toBeHidden();
  await expect(calendar(page)).toBeVisible();
  await openSettings(page);
  await page.keyboard.press('p');
  await expect(contacts(page)).toBeVisible();
  await openSettings(page);
  await page.keyboard.press('Escape');
  await expect(settings(page)).toBeHidden();
  await expect(contacts(page)).toBeVisible();
  await openSettings(page);
  await footer(page).getByRole('button', { name: 'Settings', exact: true }).click();
  await expect(contacts(page)).toBeVisible();
  await bar.getByRole('button', { name: 'Mail', exact: true }).click();
  await expect(messageList(page)).toBeVisible();
});

test('every footer tooltip stays inside the window', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const viewport = page.viewportSize();
  const buttons = footer(page).locator('[data-tooltip]');
  const count = await buttons.count();
  expect(count).toBeGreaterThanOrEqual(6);
  const tooltip = page.locator('.tooltip.visible');
  for (let index = 0; index < count; index += 1) {
    const button = buttons.nth(index);
    const text = await button.getAttribute('data-tooltip');
    await button.hover();
    await expect(tooltip).toHaveText(text);
    await expect(tooltip).toHaveCSS('opacity', '1');
    const box = await tooltip.boundingBox();
    expect(box.x, text).toBeGreaterThanOrEqual(0);
    expect(box.y, text).toBeGreaterThanOrEqual(0);
    expect(box.x + box.width, text).toBeLessThanOrEqual(viewport.width);
    expect(box.y + box.height, text).toBeLessThanOrEqual(viewport.height);
    if (index === 0) await shoot(page, 'footer-tooltip', footer(page));
  }
  // At the window's right edge too: the reader's last toolbar button.
  await openMessage(page, /revised floor plan/);
  const print = reader(page).getByRole('button', { name: 'Print' }).first();
  await print.hover();
  await expect(tooltip).toHaveText(await print.getAttribute('data-tooltip'));
  await expect(tooltip).toHaveCSS('opacity', '1');
  const edge = await tooltip.boundingBox();
  expect(edge.x + edge.width).toBeLessThanOrEqual(viewport.width);
  // Away from the controls, the hint goes.
  await page.mouse.move(1, 1);
  await expect(tooltip).toHaveCount(0);
});

test('a tooltip shows on keyboard focus, describes its control and goes on a key or a scroll', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const tooltip = page.locator('.tooltip.visible');
  const gear = footer(page).getByRole('button', { name: 'Settings', exact: true });
  const sync = footer(page).getByRole('button', { name: 'Sync now', exact: true });

  // Keyboard focus shows the hint.
  // (WebKit's Tab may skip buttons; focus that follows a key press is keyboard focus too.)
  await page.keyboard.press('Shift');
  await sync.focus();
  await expect(sync).toBeFocused();
  expect(await sync.evaluate((element) => element.matches(':focus-visible'))).toBe(true);
  await expect(tooltip).toHaveText('Sync now');
  // A hint that only repeats the name describes nothing.
  await expect(sync).not.toHaveAttribute('aria-describedby');
  // The gear's adds the shortcut to the name: it is the gear's description.
  await gear.hover();
  await expect(tooltip).toHaveText(await gear.getAttribute('data-tooltip'));
  await expect(gear).toHaveAttribute('aria-describedby', 'hermod-tooltip');
  await expect(gear).toHaveAccessibleDescription(await gear.getAttribute('data-tooltip'));
  await expect(gear).toHaveAccessibleName('Settings');

  // A key press hides it (and drops the description) ...
  await page.keyboard.press('Shift');
  await expect(tooltip).toHaveCount(0);
  await expect(gear).not.toHaveAttribute('aria-describedby');

  // ... and so does a scroll of any element: the hint would stay behind.
  await page.mouse.move(1, 1);
  await gear.hover();
  await expect(tooltip).toHaveCount(1);
  await sidebar(page).locator('.mailbox-nav').evaluate((element) => element.dispatchEvent(new Event('scroll')));
  await expect(tooltip).toHaveCount(0);
});

test('the Help menu: shortcuts, documentation, intro and about', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const help = footer(page).getByRole('button', { name: 'Help', exact: true });
  await help.click();
  const menu = page.getByRole('menu', { name: 'Help' });
  await expect(menu).toBeVisible();
  for (const name of ['Keyboard shortcuts', 'Documentation', 'Intro tour', 'About Hermod']) {
    await expect(menu.getByRole('menuitem', { name })).toBeVisible();
  }
  const box = await menu.boundingBox();
  expect(box.y + box.height).toBeLessThanOrEqual(page.viewportSize().height);
  await shoot(page, 'footer-help-menu');

  // Escape closes it and gives the button the focus back.
  await page.keyboard.press('Escape');
  await expect(menu).toBeHidden();
  await expect(help).toBeFocused();

  await help.click();
  await menu.getByRole('menuitem', { name: 'Keyboard shortcuts' }).click();
  await expect(dialog(page).getByRole('heading', { name: 'Keyboard shortcuts' })).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(dialog(page)).toBeHidden();
  // The ? key still opens them.
  await page.keyboard.press('?');
  await expect(dialog(page).getByRole('heading', { name: 'Keyboard shortcuts' })).toBeVisible();
  await page.keyboard.press('Escape');

  await help.click();
  await menu.getByRole('menuitem', { name: 'Documentation' }).click();
  await expect.poll(() => app.bridge.callsOf('open_url').length).toBe(1);
  expect(app.bridge.callsOf('open_url')[0].args.url).toMatch(/^https:\/\/github\.com\/dfuchss\/hermod\/.*docs/);

  await help.click();
  await menu.getByRole('menuitem', { name: 'About Hermod' }).click();
  const about = dialog(page);
  await expect(about.getByRole('heading', { name: 'Hermod' })).toBeVisible();
  await expect(about).toContainText(/Version \d+\.\d+/);
  await expect(about).toContainText('GPL-3.0-or-later');
  await shoot(page, 'footer-about');
  await about.getByRole('button', { name: 'Close' }).click();
  await expect(about).toBeHidden();

  // With an account, the intro opens only from the menu.
  await expect(intro(page)).toBeHidden();
  await help.click();
  await menu.getByRole('menuitem', { name: 'Intro tour' }).click();
  await expect(intro(page).getByRole('heading', { name: 'Add your mail account' })).toBeVisible();
  await expect(intro(page)).toContainText(/Added: /);
  await intro(page).getByRole('button', { name: 'Skip' }).click();
  await expect(intro(page)).toBeHidden();
});
