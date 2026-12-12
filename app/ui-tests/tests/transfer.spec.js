// Import and export: mail files into a folder (with its summary and the duplicates of a second
// import), a folder to an mbox file, a message as .eml, and the settings. The demo backend
// stands in for the file dialogs with files of its own.
import { test, expect, shoot } from '../support/fixtures.js';
import { dialog, mailbox, openMessage, row, toast, waitForInbox } from '../support/ui.js';

const folderMenu = (page) => page.getByRole('menu', { name: 'Folder actions' });

async function importInto(page, folder) {
  await folder.click({ button: 'right' });
  await folderMenu(page).getByRole('menuitem', { name: 'Import mail…' }).click();
  const summary = dialog(page);
  await expect(summary.getByRole('heading', { name: 'Import finished' })).toBeVisible();
  return summary;
}

test('import mail into a folder, again for duplicates, and export it', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const receipts = mailbox(page, 'Work', 'Receipts');

  const summary = await importInto(page, receipts);
  await expect(summary).toContainText('2 messages imported into Receipts.');
  await expect(summary).toContainText('1 message skipped: marked deleted in the file.');
  await expect(summary.getByRole('list', { name: 'Messages not imported' })).toContainText('You won!');
  await shoot(page, 'transfer-import-summary');
  await summary.getByRole('button', { name: 'Close' }).click();
  await expect(summary).toBeHidden();

  // They go up to the server and come back with the next sync.
  await receipts.click();
  await expect(row(page, /Postcard from Lisbon/)).toBeVisible({ timeout: 30_000 });
  await expect(row(page, /Your invoice for January/)).toBeVisible();
  await expect(row(page, /You won!/)).toHaveCount(0);

  const again = await importInto(page, receipts);
  await expect(again).toContainText('0 messages imported into Receipts.');
  await expect(again).toContainText('2 messages left out: the folder has them already.');
  await again.getByRole('button', { name: 'Close' }).click();

  await receipts.click({ button: 'right' });
  await folderMenu(page).getByRole('menuitem', { name: 'Export folder…' }).click();
  await expect(toast(page, /Exported \d+ messages? from Receipts\./)).toBeVisible();
});

test('save the open message as .eml', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /revised floor plan/);
  await page.getByRole('toolbar', { name: 'Message actions' }).getByRole('button', { name: 'Save as .eml' }).click();
  await expect(toast(page, 'Saved the message.')).toBeVisible();
});

test('settings: export, and import a new account that then asks for its password', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'Accounts' }).click();

  await settings.getByRole('button', { name: 'Export settings…' }).click();
  await expect(toast(page, 'Saved the settings, without passwords.')).toBeVisible();

  await settings.getByRole('button', { name: 'Import settings…' }).click();
  const choice = dialog(page);
  await expect(choice.getByRole('heading', { name: 'Import settings' })).toBeVisible();
  const travel = choice.getByRole('checkbox', { name: /travel/ });
  await expect(travel).toBeChecked();
  await expect(choice).toContainText('New');
  await shoot(page, 'transfer-settings-preview');
  await choice.getByRole('button', { name: 'Import' }).click();

  const password = dialog(page);
  await expect(password.getByRole('heading', { name: 'Password for travel' })).toBeVisible();
  await password.getByRole('button', { name: 'Later' }).click();
  await expect(settings.locator('.account-row').filter({ hasText: 'travel' })).toBeVisible();
});
