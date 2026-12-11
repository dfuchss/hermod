// Flow: mail rules. A rule made from a message in the reader, listed in the settings, run on
// a folder from its menu, then turned off and deleted.
import { test, expect, shoot } from '../support/fixtures.js';
import { dialog, mailbox, openMessage, row, toast, waitForInbox } from '../support/ui.js';

test('create a rule from a message and run it on the inbox', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /Lunch on Friday/);
  await page.getByRole('button', { name: 'Create rule from this message…' }).click();

  // The editor comes pre-filled with the sender and the subject.
  const form = dialog(page);
  await expect(form.getByRole('heading', { name: 'New rule' })).toBeVisible();
  await expect(form.getByLabel('Name')).toHaveValue('Mail from kenji.mori@larkspur.example');
  const texts = form.getByLabel('Text');
  await expect(texts.first()).toHaveValue('kenji.mori@larkspur.example');
  await expect(texts.nth(1)).toHaveValue('Lunch on Friday?');

  // Without a folder it cannot be saved.
  await form.getByRole('button', { name: 'Save rule' }).click();
  await expect(form.getByRole('alert')).toContainText('folder');
  // Only the sender counts: the subject condition goes.
  await form.getByRole('button', { name: 'Remove condition' }).nth(1).click();
  await expect(texts).toHaveCount(1);
  await form.getByLabel('Folder').selectOption({ label: 'Receipts' });
  await shoot(page, 'rules-editor');
  await form.getByRole('button', { name: 'Save rule' }).click();
  await expect(form).toBeHidden();

  // Listed in the settings.
  await page.keyboard.press('Meta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  const sections = settings.getByRole('navigation', { name: 'Settings sections' });
  await sections.getByRole('button', { name: 'Rules' }).click();
  const list = settings.getByRole('list', { name: 'Rules' });
  await expect(list.getByRole('listitem')).toHaveCount(1);
  await expect(list).toContainText('Mail from kenji.mori@larkspur.example');
  await expect(list).toContainText('Move to Receipts');
  await shoot(page, 'rules-settings');
  await settings.getByRole('button', { name: 'Close settings' }).click();

  // Run on the inbox: both of Kenji's messages move to Receipts.
  await mailbox(page, 'Work', /^Inbox/).click({ button: 'right' });
  await page.getByRole('menu', { name: 'Folder actions' }).getByRole('menuitem', { name: 'Run rules now' }).click();
  await expect(toast(page, /Rules handled 2 of \d+ messages/)).toBeVisible();
  await expect(row(page, /Lunch on Friday/)).toHaveCount(0);
  await expect(row(page, /BIM model handover checklist/)).toHaveCount(0);
  await mailbox(page, 'Work', 'Receipts').click();
  await expect(row(page, /Lunch on Friday/)).toBeVisible();
  await expect(row(page, /BIM model handover checklist/)).toBeVisible();

  // Turned off, then deleted. The settings open on General again.
  await page.keyboard.press('Meta+,');
  await sections.getByRole('button', { name: 'Rules' }).click();
  const rule = list.getByRole('listitem').first();
  await rule.getByRole('checkbox').uncheck();
  await expect(rule).toHaveClass(/off/);
  await rule.getByRole('button', { name: 'Delete' }).click();
  await expect(settings.getByText('No rules yet.')).toBeVisible();
});
