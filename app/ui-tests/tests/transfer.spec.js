// Import and export: mail files into a folder (with its summary and the duplicates of a second
// import), an .eml folder tree into the POP3 account and a folder as such a tree, a folder to an
// mbox file, a message as .eml, and the settings. The demo backend
// stands in for the file dialogs with files of its own.
import { test, expect, shoot } from '../support/fixtures.js';
import { dialog, mailbox, openMessage, row, sidebar, toast, waitForInbox } from '../support/ui.js';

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

test('import an .eml folder tree into the POP3 account, again for duplicates, and export it', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  const header = sidebar(page).getByRole('button', { name: /Club POP3$/ });

  // Offered for the POP3 account only.
  await mailbox(page, 'Work', 'Receipts').click({ button: 'right' });
  await expect(folderMenu(page).getByRole('menuitem', { name: /Import \.eml folder tree/ })).toHaveCount(0);
  await expect(folderMenu(page).getByRole('menuitem', { name: 'Export as .eml folder tree…' })).toBeVisible();
  await page.keyboard.press('Escape');

  await header.click({ button: 'right' });
  await folderMenu(page).getByRole('menuitem', { name: 'Import .eml folder tree…' }).click();
  const summary = dialog(page);
  await expect(summary.getByRole('heading', { name: 'Import finished' })).toBeVisible();
  await expect(summary).toContainText('4 messages imported into Club.');
  await expect(summary).toContainText('3 folders created.');
  await expect(summary).toContainText('1 message left out: the account has them already.');
  await expect(summary).toContainText('1 message could not be imported.');
  await expect(summary.getByRole('list', { name: 'Messages not imported' })).toContainText('0006.eml');
  await shoot(page, 'transfer-tree-import-summary');
  await summary.getByRole('button', { name: 'Close' }).click();
  await expect(summary).toBeHidden();

  // The tree is nested in the sidebar, its mail read.
  const results = mailbox(page, 'Club POP3', '2015');
  await expect(results).toBeVisible();
  await results.click();
  await expect(row(page, /Results of the autumn regatta/)).toBeVisible();

  await header.click({ button: 'right' });
  await folderMenu(page).getByRole('menuitem', { name: 'Import .eml folder tree…' }).click();
  await expect(summary).toContainText('0 messages imported into Club.');
  await expect(summary).toContainText('5 messages left out: the account has them already.');
  await summary.getByRole('button', { name: 'Close' }).click();

  await mailbox(page, 'Club POP3', 'Club archive').click({ button: 'right' });
  await folderMenu(page).getByRole('menuitem', { name: 'Export as .eml folder tree…' }).click();
  await expect(toast(page, 'Exported 4 messages from Club archive.')).toBeVisible();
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
