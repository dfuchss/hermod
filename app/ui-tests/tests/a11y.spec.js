// Flow 7: accessibility smoke test with axe-core on the main views, in both themes.
import AxeBuilder from '@axe-core/playwright';
import { test, expect } from '../support/fixtures.js';
import { openMessage, sidebar, waitForInbox } from '../support/ui.js';

/** Serious and critical violations, as `rule: target` lines. */
async function violations(page) {
  const results = await new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa']).analyze();
  return results.violations
    .filter((violation) => ['serious', 'critical'].includes(violation.impact))
    .flatMap((violation) => violation.nodes.map((node) => `${violation.id}: ${node.target.join(' ')}`));
}

async function check(page, view) {
  for (const scheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme: scheme });
    expect(await violations(page), `${view} (${scheme})`).toEqual([]);
  }
  await page.emulateMedia({ colorScheme: 'light' });
}

test('axe: inbox, reader, settings, contacts, calendar, compose', async ({ app }) => {
  // Two dozen axe runs of 3 to 5 s each on Windows.
  test.setTimeout(240_000);
  const page = app.main;
  await waitForInbox(page);
  await check(page, 'inbox');
  // The search box's suggestions and its filter help (their fade-in would count as low contrast).
  const box = page.getByRole('combobox', { name: 'Search mail' });
  await box.focus();
  const suggestions = page.locator('.search-suggestions');
  await expect(suggestions).toBeVisible();
  await suggestions.evaluate((popup) => Promise.all(popup.getAnimations().map((animation) => animation.finished)));
  await check(page, 'search suggestions');
  await page.getByRole('button', { name: 'Search filters' }).click();
  const help = page.locator('.search-help');
  await expect(help).toBeVisible();
  await help.evaluate((panel) => Promise.all(panel.getAnimations().map((animation) => animation.finished)));
  await check(page, 'search filter help');
  await page.keyboard.press('Escape');
  await expect(help).toBeHidden();
  await openMessage(page, /revised floor plan/);
  await check(page, 'reader');
  await page.keyboard.press('Meta+,');
  await expect(page.getByRole('region', { name: 'Settings' })).toBeVisible();
  await check(page, 'settings');
  await page.getByRole('checkbox', { name: 'All unread' }).check();
  await expect(page.getByRole('checkbox', { name: 'Work', exact: true })).toBeVisible();
  await check(page, 'settings of All unread');
  await page.getByRole('button', { name: 'Close settings' }).click();
  await sidebar(page).getByRole('button', { name: /^All unread/ }).click();
  await expect(page.getByRole('columnheader', { name: 'Account', exact: true })).toBeVisible();
  await check(page, 'all unread');
  await page.keyboard.press('Meta+3');
  await expect(page.getByRole('region', { name: 'Contacts' })).toBeVisible();
  await check(page, 'contacts');
  await page.getByRole('button', { name: 'Calendar' }).click();
  await expect(page.getByRole('region', { name: 'Calendar' })).toBeVisible();
  await check(page, 'calendar');
  await page.getByRole('button', { name: 'New message' }).click();
  const compose = await app.compose();
  await expect(compose.getByRole('combobox', { name: 'To' })).toBeVisible();
  await check(compose, 'compose');
  // The recipient chips (one of them no address) and the open From list.
  await compose.getByRole('combobox', { name: 'To' }).fill('farah.haddad@larkspur.example.invalid, not an address, ');
  await expect(compose.getByRole('list', { name: 'To recipients' }).getByRole('listitem')).toHaveCount(2);
  await check(compose, 'compose with recipients');
  await compose.getByRole('combobox', { name: 'From' }).click();
  const fromList = compose.getByRole('listbox', { name: 'From' });
  await expect(fromList).toBeVisible();
  // Its fade-in would count as low contrast.
  await fromList.evaluate((list) => Promise.all(list.getAnimations().map((animation) => animation.finished)));
  await check(compose, 'compose with the From list');
});
