// Flow: the user's own event with attendees. Invite someone from the event editor (with the
// address book's suggestions), confirm the mail (Hermod sends it: the demo's server does not
// schedule), see the attendees' answers; a move with changes and a delete say what happens.
import { test, expect, shoot } from '../support/fixtures.js';
import { dialog, waitForInbox } from '../support/ui.js';

const calendar = (page) => page.getByRole('region', { name: 'Calendar' });

test('invitation: invite people to an event, confirm the mail, see their answers', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.getByRole('button', { name: 'Calendar' }).click();
  await expect(calendar(page)).toBeVisible();
  await calendar(page).getByRole('group', { name: 'View' }).getByRole('button', { name: 'List' }).click();

  await page.keyboard.press('n');
  const editor = dialog(page);
  await editor.getByRole('textbox', { name: 'Title' }).fill('Facade walkthrough');
  const attendees = editor.getByRole('combobox', { name: 'Attendees' });
  await attendees.pressSequentially('farah');
  const suggestions = editor.getByRole('listbox', { name: 'Suggested recipients' });
  await expect(suggestions.getByRole('option').first()).toContainText('Farah Haddad');
  await attendees.press('Enter');
  await expect(editor.getByRole('list', { name: 'Attendees recipients' }).getByRole('listitem'))
    .toHaveCount(1);
  await editor.getByRole('textbox', { name: 'Notes' }).fill('Bring the drawings.');

  // Saving asks first, and Back keeps the editor open with nothing saved.
  await editor.getByRole('button', { name: 'Save' }).click();
  const confirm = editor.getByRole('group', { name: 'Send invitations' });
  await expect(confirm.getByText('Hermod will email invitations to 1 person.')).toBeVisible();
  await expect(confirm).toContainText('Farah Haddad');
  await expect(confirm).toContainText('Notes are included.');
  await shoot(page, 'event-invitations-confirm');
  await confirm.getByRole('button', { name: 'Back' }).click();
  await expect(confirm).toHaveCount(0);
  expect(app.bridge.callsOf('create_event')).toHaveLength(0);

  await editor.getByRole('button', { name: 'Save' }).click();
  await confirm.getByRole('button', { name: 'Send' }).click();
  await expect(page.getByText(/Event saved; the mail goes out/)).toBeVisible();
  expect(app.bridge.callsOf('create_event').at(-1).error).toBeUndefined();

  // The event lists who is invited and their answer.
  await calendar(page).getByText('Facade walkthrough').first().click();
  const answers = editor.getByRole('list', { name: 'Answers' });
  await expect(answers.getByRole('listitem')).toHaveCount(1);
  await expect(answers).toContainText('Farah Haddad');
  await expect(answers).toContainText('No answer yet');
  await shoot(page, 'event-attendees');

  // Changes do not go along with a move: refused before anything is saved or mailed.
  await editor.getByRole('textbox', { name: 'Title' }).fill('Facade walkthrough, moved');
  await editor.getByRole('button', { name: 'Move to…' }).click();
  await page.locator('dialog.move-dialog[open] .move-group').getByRole('button').first().click();
  await expect(page.getByText(/This event has attendees/)).toBeVisible();
  expect(app.bridge.callsOf('update_event')).toHaveLength(0);
  expect(app.bridge.callsOf('move_event')).toHaveLength(0);
  await editor.getByRole('textbox', { name: 'Title' }).fill('Facade walkthrough');

  // Deleting it says who is told, and deletes once that is known.
  await editor.getByRole('button', { name: 'Delete' }).click();
  const armed = editor.getByRole('button', { name: /send cancellations to 1 person/ });
  await expect(armed).toBeVisible();
  await armed.click();
  await expect(page.getByText(/Event deleted; the attendees are told/)).toBeVisible();
  expect(app.bridge.callsOf('delete_event').at(-1).error).toBeUndefined();
});
