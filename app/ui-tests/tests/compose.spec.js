// Flow 3: writing mail in the compose window.
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { test, expect, shoot } from '../support/fixtures.js';
import { mailbox, openMessage, row, waitForInbox } from '../support/ui.js';

/** Picks the From address `address` in the identity picker of `page`. */
async function chooseFrom(page, address) {
  await page.getByRole('combobox', { name: 'From' }).click();
  await page.getByRole('listbox', { name: 'From' }).getByRole('option', { name: new RegExp(address.replace(/\./g, '\\.')) }).click();
  await expect(page.getByRole('combobox', { name: 'From' })).toContainText(address);
}

const composeFields = (page) => ({
  from: page.getByRole('combobox', { name: 'From' }),
  to: page.getByRole('combobox', { name: 'To' }),
  /** The finished addresses of To, as chips (their title is the full address). */
  toChips: page.getByRole('list', { name: 'To recipients' }).getByRole('listitem'),
  subject: page.getByRole('textbox', { name: 'Subject' }),
  body: page.getByRole('textbox', { name: 'Message (Markdown)' }),
});

test('compose: autocomplete, Markdown, attachment, send, undo send', async ({ app }, testInfo) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('c');
  const compose = await app.compose();
  const fields = composeFields(compose);
  await expect(fields.to).toBeVisible();

  // Recipient autocomplete from the demo address book.
  await fields.to.pressSequentially('farah');
  const suggestions = compose.getByRole('listbox', { name: 'Suggested recipients' });
  await expect(suggestions.getByRole('option').first()).toContainText('Farah Haddad');
  await shoot(compose, 'compose-autocomplete');
  await fields.to.press('Enter');
  await expect(fields.to).toHaveValue('');
  await expect(fields.toChips).toHaveText(['Farah Haddad farah.haddad@larkspur.example.invalid']);
  await expect(fields.toChips.first()).toHaveAttribute('title', 'Farah Haddad <farah.haddad@larkspur.example.invalid>');

  await fields.subject.fill('Daylight figures for the north wing');
  await fields.body.fill('Hi Farah,\n\nthe **new figures** are attached:\n\n- level 2: 340 lx\n- level 3: 410 lx\n');
  mkdirSync(testInfo.outputDir, { recursive: true });
  const file = join(testInfo.outputDir, 'daylight.csv');
  writeFileSync(file, 'level,lux\n2,340\n3,410\n');
  await compose.locator('input.file-input').setInputFiles(file);
  await expect(compose.getByText('daylight.csv')).toBeVisible();
  await shoot(compose, 'compose-filled');

  // Send: the window closes and the main window offers Undo.
  await compose.keyboard.press('Meta+Enter');
  await app.bridge.waitForWindow(/^compose-/, { gone: true });
  await expect(page.getByText('Message queued for sending')).toBeVisible();
  await shoot(page, 'compose-queued');
  await page.getByRole('button', { name: 'Undo' }).click();
  await expect(page.getByText('Not sent: the message is open again')).toBeVisible();

  // The message is open again, as it was; this time it goes.
  const again = await app.compose();
  await expect(composeFields(again).subject).toHaveValue('Daylight figures for the north wing');
  await expect(again.getByText('daylight.csv')).toBeVisible();
  await again.getByRole('button', { name: /^Send/ }).click();
  await app.bridge.waitForWindow(/^compose-/, { gone: true });
  await expect(page.getByText('Message queued for sending')).toBeVisible();
  // After the undo window it is in Sent.
  await mailbox(page, 'Work', 'Sent').click();
  await expect(row(page, /Daylight figures/)).toBeVisible({ timeout: 30_000 });
  await openMessage(page, /Daylight figures/);
  // Written in Hermod: its Markdown shows formatted.
  await expect(page.getByRole('region', { name: 'Message', exact: true })
    .locator('iframe[title="Formatted message"]')).toHaveAttribute('srcdoc', /new figures/);
});

test('Enter never sends: it finishes an address; an empty subject asks first', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('c');
  const compose = await app.compose();
  const fields = composeFields(compose);
  await expect(fields.to).toBeVisible();

  // An input method's Enter confirms its candidate: WebKit sends it as key code 229 after the
  // composition ended. It takes no suggestion, finishes no address and sends nothing, Ctrl or not.
  const imeEnter = (modifier) =>
    fields.to.evaluate((input, modifier) => {
      const event = new KeyboardEvent('keydown', {
        key: 'Enter', keyCode: 229, ctrlKey: modifier, metaKey: modifier, bubbles: true, cancelable: true,
      });
      if (event.keyCode !== 229) Object.defineProperty(event, 'keyCode', { get: () => 229 });
      input.dispatchEvent(event);
    }, modifier);
  const suggestions = compose.getByRole('listbox', { name: 'Suggested recipients' });
  await fields.to.pressSequentially('farah');
  await expect(suggestions.getByRole('option').first()).toContainText('Farah Haddad');
  await imeEnter(false);
  await expect(fields.to).toHaveValue('farah');

  // Enter in To (no suggestion open) finishes the address, ready for the next one.
  await fields.to.fill('quinn.zephyr@nowhere.invalid');
  await expect(suggestions).toBeHidden();
  await imeEnter(false);
  await imeEnter(true);
  await expect(fields.to).toHaveValue('quinn.zephyr@nowhere.invalid');
  await fields.to.press('Enter');
  await expect(fields.to).toHaveValue('');
  await expect(fields.toChips).toHaveText(['quinn.zephyr@nowhere.invalid']);
  // Enter in Subject does nothing either.
  await fields.subject.press('Enter');
  await compose.waitForTimeout(500);
  expect(app.bridge.callsOf('send_compose')).toHaveLength(0);
  await expect(fields.to).toBeVisible();
  // Nor did the Ctrl+Enter of the input method ask about the subject.
  await expect(compose.getByRole('alertdialog', { name: 'No subject' })).toBeHidden();

  // Cmd/Ctrl+Enter sends, but without a subject it asks first.
  await fields.body.fill('Just the figures.');
  await fields.body.press('ControlOrMeta+Enter');
  const question = compose.getByRole('alertdialog', { name: 'No subject' });
  await expect(question).toBeVisible();
  await expect(fields.subject).toBeFocused();
  expect(app.bridge.callsOf('send_compose')).toHaveLength(0);
  await shoot(compose, 'compose-no-subject');
  await question.getByRole('button', { name: 'Send without subject' }).click();
  await app.bridge.waitForWindow(/^compose-/, { gone: true });
  expect(app.bridge.callsOf('send_compose')).toHaveLength(1);
  await expect(page.getByText('Message queued for sending')).toBeVisible();
});

test('recipient chips and the From list work from the keyboard', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('c');
  const compose = await app.compose();
  const fields = composeFields(compose);
  await expect(fields.to).toBeVisible();

  // Several addresses pasted at once: the finished ones become chips, what is no address shows so.
  await fields.to.fill('ann@example.invalid, not an address; "Doe, Jane" <jane@example.invalid>, cy');
  // A name always comes with its address: a name alone could pass for anyone.
  await expect(fields.toChips).toHaveText(['ann@example.invalid', /^not an address/, 'Doe, Jane jane@example.invalid']);
  await expect(fields.toChips.nth(1)).toHaveClass(/invalid/);
  await expect(fields.toChips.nth(1)).toContainText('not a valid address');
  await expect(fields.toChips.nth(0)).not.toHaveClass(/invalid/);
  await expect(fields.to).toHaveValue('cy');
  await fields.to.press('Enter');
  await expect(fields.toChips).toHaveCount(4);

  // Backspace in the empty field removes the last chip.
  await fields.to.press('Backspace');
  await expect(fields.toChips).toHaveCount(3);
  await expect(fields.to).toHaveValue('');

  // The left arrow goes to the chips; Enter puts one back into the field to be edited.
  await fields.to.press('ArrowLeft');
  await expect(fields.toChips.nth(2)).toBeFocused();
  await compose.keyboard.press('ArrowLeft');
  await expect(fields.toChips.nth(1)).toBeFocused();
  await compose.keyboard.press('Enter');
  await expect(fields.to).toBeFocused();
  await expect(fields.to).toHaveValue('not an address');
  await expect(fields.toChips).toHaveText(['ann@example.invalid', 'Doe, Jane jane@example.invalid']);
  await fields.to.fill('bo@example.invalid');
  await fields.to.press('Enter');
  await expect(fields.toChips).toHaveText(['ann@example.invalid', 'Doe, Jane jane@example.invalid', 'bo@example.invalid']);

  // Home and Delete: the first chip goes, the focus returns to the field.
  await fields.to.press('ArrowLeft');
  await compose.keyboard.press('Home');
  await expect(fields.toChips.first()).toBeFocused();
  await compose.keyboard.press('Delete');
  await expect(fields.toChips).toHaveText(['Doe, Jane jane@example.invalid', 'bo@example.invalid']);
  await expect(fields.to).toBeFocused();

  // A double-click edits a chip too.
  await fields.toChips.last().dblclick();
  await expect(fields.to).toHaveValue('bo@example.invalid');
  await expect(fields.toChips).toHaveText(['Doe, Jane jane@example.invalid']);

  // The From list: arrows open and move, Escape closes only the list, Enter chooses.
  const list = compose.getByRole('listbox', { name: 'From' });
  await fields.from.focus();
  await compose.keyboard.press('ArrowDown');
  await expect(list).toBeVisible();
  await expect(fields.from).toHaveAttribute('aria-expanded', 'true');
  await expect(fields.from).toHaveAttribute('aria-activedescendant', 'compose-from-0');
  await compose.keyboard.press('Escape');
  await expect(list).toBeHidden();
  await expect(fields.from).toBeFocused();
  await compose.keyboard.press('r');
  await expect(list).toBeVisible();
  await expect(fields.from).toHaveAttribute('aria-activedescendant', 'compose-from-1');
  await compose.keyboard.press('Enter');
  await expect(list).toBeHidden();
  await expect(fields.from).toContainText('robin.vale@fjordmail.example');
  await compose.keyboard.press('Tab');
  await expect(fields.from).not.toBeFocused();
  expect(app.bridge.callsOf('send_compose')).toHaveLength(0);
});

test('the From list follows a moving pointer, not one it opens under', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('c');
  const compose = await app.compose();
  const fields = composeFields(compose);
  const list = compose.getByRole('listbox', { name: 'From' });
  const second = list.getByRole('option').nth(1);

  await fields.from.focus();
  await compose.keyboard.press('ArrowDown');
  await expect(list).toBeVisible();
  await second.hover();
  await expect(fields.from).toHaveAttribute('aria-activedescendant', 'compose-from-1');

  // The pointer rests where the second entry shows; opened by key, the list keeps the key's.
  await compose.keyboard.press('Escape');
  await expect(list).toBeHidden();
  await compose.keyboard.press('ArrowDown');
  await expect(list).toBeVisible();
  await compose.waitForTimeout(300);
  await expect(fields.from).toHaveAttribute('aria-activedescendant', 'compose-from-0');
  await compose.keyboard.press('Escape');
});

test('drafts save on their own; discarding asks first', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.getByRole('button', { name: 'New message' }).click();
  const compose = await app.compose();
  const fields = composeFields(compose);
  await fields.subject.fill('Notes for the Harbor kickoff');
  await fields.body.fill('Agenda: scope, budget, timeline.');
  // Robin has an own key: every draft is kept encrypted to it, also one sent unencrypted.
  await expect(compose.getByText('Saved encrypted', { exact: true })).toBeVisible({ timeout: 15_000 });
  await mailbox(page, 'Work', 'Drafts').click();
  const drafts = page.getByRole('list', { name: 'Drafts' });
  await expect(drafts.getByRole('listitem').filter({ hasText: 'Harbor kickoff' })).toBeVisible();
  await shoot(page, 'compose-drafts-list');

  await compose.getByRole('button', { name: 'Discard draft' }).click();
  const confirm = compose.getByRole('alertdialog', { name: 'Discard draft' });
  await expect(confirm).toBeVisible();
  await shoot(compose, 'compose-discard-confirm');
  await confirm.getByRole('button', { name: 'Keep editing' }).click();
  await expect(confirm).toBeHidden();
  await expect(fields.subject).toHaveValue('Notes for the Harbor kickoff');

  await compose.getByRole('button', { name: 'Discard draft' }).click();
  await confirm.getByRole('button', { name: 'Discard' }).click();
  await app.bridge.waitForWindow(/^compose-/, { gone: true });
  await expect(drafts.getByRole('listitem').filter({ hasText: 'Harbor kickoff' })).toHaveCount(0);
});

test('compose: one usable scheme has no switch; without an own key only Encrypt works', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.getByRole('button', { name: 'New message' }).click();
  const compose = await app.compose();
  const fields = composeFields(compose);
  const toggles = compose.getByRole('group', { name: 'Signing and encryption' });
  const sign = toggles.getByRole('button', { name: /^Sign\b/ });
  const encrypt = toggles.getByRole('button', { name: /^Encrypt\b/ });
  // The demo has OpenPGP only (no gpgsm): no OpenPGP/S/MIME switch.
  await expect(sign).toBeEnabled();
  await expect(toggles.getByRole('group', { name: 'Scheme' })).toHaveCount(0);

  // The POP3 account has no own key: it cannot sign, but it can encrypt.
  await chooseFrom(compose, 'robin.vale@heathermail.example');
  await expect(sign).toBeDisabled();
  await expect(encrypt).toBeEnabled();
  await fields.to.fill('Mara Lindqvist <mara@larkspur.example>');
  // fill focuses the field itself: a click would wait on the suggestion list still over it.
  await fields.subject.fill('Lighting budget');
  await encrypt.click();
  await expect(encrypt).toHaveAttribute('aria-pressed', 'true');
  const note = compose.getByRole('note').filter({ hasText: 'You will not be able to read this message' });
  await expect(note).toBeVisible();
  await expect(note).toContainText('your copy in Sent is unreadable to you too');
  await expect(note).toContainText('Its draft is saved unencrypted');
  const keys = compose.getByRole('region', { name: 'Encryption keys' });
  await expect(keys).toContainText('encrypted for these keys only');
  await expect(keys).toContainText('Verified key', { timeout: 15_000 });
  await expect(toggles.getByRole('group', { name: 'Scheme' })).toHaveCount(0);
  await fields.body.fill('The figures follow on Monday.');
  await expect(compose.getByText('Saved', { exact: true })).toBeVisible({ timeout: 15_000 });
  await expect(compose.getByRole('button', { name: /^Send/ })).toBeEnabled();
  await shoot(compose, 'compose-no-own-key');
});

test('a reply comes from the address the mail went to, with its reply signature', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  // Give the Personal address a signature for replies.
  await page.getByRole('button', { name: 'Settings' }).click();
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('button', { name: 'Identities', exact: true }).click();
  const picker = settings.getByRole('combobox').first();
  const personal = await picker.locator('option', { hasText: 'Personal' }).getAttribute('value');
  await picker.selectOption(personal);
  // The default radios of all addresses form one group (arrow keys move between them).
  const cards = settings.locator('.identity-card');
  const count = await cards.count();
  await settings.getByRole('button', { name: 'Add address' }).click();
  await expect(cards).toHaveCount(count + 1);
  const defaults = settings.getByRole('radio', { name: 'Default for new mail' });
  const names = await defaults.evaluateAll((radios) => radios.map((radio) => radio.name));
  expect(names[0]).toBeTruthy();
  expect(new Set(names).size).toBe(1);
  await cards.last().getByRole('button', { name: 'Remove' }).click();
  await expect(cards).toHaveCount(count);
  await cards.first().getByRole('combobox', { name: 'Signature for replies' }).selectOption({ label: 'Studio' });
  await settings.getByRole('button', { name: 'Save identities' }).click();
  await expect(page.getByText('Identities saved')).toBeVisible();
  await shoot(page, 'compose-identity-signature');
  await settings.getByRole('button', { name: 'Close settings' }).click();

  await mailbox(page, 'Personal', /^Inbox/).click();
  await openMessage(page, /Sunday dinner/);
  await page.keyboard.press('r');
  const compose = await app.compose();
  const fields = composeFields(compose);
  await expect(fields.from).toContainText('robin.vale@fjordmail.example');
  await expect(fields.body).toHaveValue(/-- \nRobin Vale {2}\nLighting design · Larkspur Studio/);
  const signature = compose.getByRole('combobox', { name: 'Signature' });
  await expect(signature).toHaveValue('s1');
  await shoot(compose, 'compose-reply-signature');

  // Another From address: its own default (none here), as nothing was picked by hand.
  await chooseFrom(compose, 'robin@larkspur.example');
  await expect(fields.body).not.toHaveValue(/Lighting design/);
  await expect(fields.body).toHaveValue(/> /);
  await expect(signature).toHaveValue('');
});

test('the signature picker switches the signature and leaves the text alone', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('c');
  const compose = await app.compose();
  const fields = composeFields(compose);
  const signature = compose.getByRole('combobox', { name: 'Signature' });
  await expect(signature).toHaveValue('');
  const text = 'Hi Farah,\n\nsee you at the site.';
  await fields.body.fill(text);

  await signature.selectOption({ label: 'Studio' });
  await expect(fields.body).toHaveValue(
    `${text}\n\n-- \nRobin Vale  \nLighting design · Larkspur Studio  \n+44 20 7946 0000\n`,
  );
  await shoot(compose, 'compose-signature-picker');
  // Typed below the signature: it stays where it is when the signature changes.
  await fields.body.evaluate((area) => area.setSelectionRange(area.value.length, area.value.length));
  await fields.body.pressSequentially('P.S. bring boots');
  await signature.selectOption({ label: 'Short' });
  await expect(fields.body).toHaveValue(`${text}\n\n-- \nRobin\nP.S. bring boots`);

  // Picked by hand, it stays with another From address.
  await chooseFrom(compose, 'robin.vale@fjordmail.example');
  await expect(signature).toHaveValue('s2');

  await signature.selectOption({ label: 'No signature' });
  await expect(fields.body).toHaveValue(`${text}\nP.S. bring boots`);
});

test('a forward of own mail keeps its copy of the signature, also opened again', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  // Work answers and forwards with the Short signature, which its sent mail carries too.
  await page.getByRole('button', { name: 'Settings' }).click();
  const settings = page.getByRole('region', { name: 'Settings' });
  await settings.getByRole('button', { name: 'Identities', exact: true }).click();
  const picker = settings.getByRole('combobox').first();
  const work = await picker.locator('option', { hasText: 'Work' }).getAttribute('value');
  await picker.selectOption(work);
  await settings.locator('.identity-card').first()
    .getByRole('combobox', { name: 'Signature for replies' }).selectOption({ label: 'Short' });
  await settings.getByRole('button', { name: 'Save identities' }).click();
  await expect(page.getByText('Identities saved')).toBeVisible();
  await settings.getByRole('button', { name: 'Close settings' }).click();

  await mailbox(page, 'Work', 'Sent').click();
  await openMessage(page, /Harbor pavilion/);
  await page.keyboard.press('f');
  const compose = await app.compose();
  const fields = composeFields(compose);
  const signature = compose.getByRole('combobox', { name: 'Signature' });
  await expect(signature).toHaveValue('s2');
  // The forwarded copy ends with the signature, and the user's own is put under it.
  const own = '\n-- \nRobin\n';
  await expect(fields.body).toHaveValue(/-- \nRobin\n\n-- \nRobin\n$/);
  const forwarded = (await fields.body.inputValue()).slice(0, -own.length);
  expect(forwarded).toMatch(/Forwarded message[\s\S]*Best regards\n\n-- \nRobin\n$/);

  // The user deletes their own signature by hand, then picks another one: the copy stays.
  await fields.body.focus();
  await fields.body.evaluate((area) => area.setSelectionRange(area.value.length, area.value.length));
  for (let typed = 0; typed < own.length; typed += 1) await compose.keyboard.press('Backspace');
  await expect(fields.body).toHaveValue(forwarded);
  await expect(signature).toHaveValue('');
  await signature.selectOption({ label: 'Studio' });
  const studio = '-- \nRobin Vale  \nLighting design · Larkspur Studio  \n+44 20 7946 0000\n';
  const signed = `${forwarded.slice(0, -1)}\n\n${studio}`;
  await expect(fields.body).toHaveValue(signed);

  // Saved with the number of the user's own block, closed, and opened again from Drafts.
  await expect.poll(() => {
    const saved = app.bridge.callsOf('save_draft').filter((call) => 'ok' in call).at(-1);
    return saved?.args.draft.body_markdown === signed ? saved.args.draft.signed : null;
  }, { timeout: 15_000 }).toEqual({ 'own-block': 1 });
  await compose.keyboard.press('Escape');
  await app.bridge.waitForWindow(/^compose-/, { gone: true });
  await mailbox(page, 'Work', 'Drafts').click();
  const drafts = page.getByRole('list', { name: 'Drafts' });
  await drafts.getByRole('listitem').filter({ hasText: 'Harbor pavilion' }).locator('.draft-open').click();
  const again = await app.compose();
  const opened = composeFields(again);
  await expect(opened.body).toHaveValue(signed);
  const reopened = again.getByRole('combobox', { name: 'Signature' });
  await expect(reopened).toHaveValue('s1');
  // Its block is the user's: swapped in place, the forwarded copy untouched, no second one.
  await reopened.selectOption({ label: 'Short' });
  await expect(opened.body).toHaveValue(`${forwarded.slice(0, -1)}\n\n-- \nRobin\n`);
});

/**
 * Holds back the answers to command `cmd` until `finish(error)`: with an error, the command
 * fails with it and never reaches the app; without one, it runs.
 */
function hangCommand(bridge, cmd) {
  const call = bridge.call.bind(bridge);
  const waiting = Promise.withResolvers();
  const asked = [];
  bridge.call = async (window, name, args) => {
    if (name !== cmd) return call(window, name, args);
    asked.push(args);
    const error = await waiting.promise;
    return error ? { error } : call(window, name, args);
  };
  return {
    asked,
    finish(error) {
      bridge.call = call;
      waiting.resolve(error);
    },
  };
}

/** Opens a compose window with a message ready to send, the focus in the text. */
async function readyToSend(app, subject) {
  await waitForInbox(app.main);
  await app.main.keyboard.press('c');
  const compose = await app.compose();
  const fields = composeFields(compose);
  await fields.to.fill('quinn.zephyr@nowhere.invalid');
  await fields.to.press('Enter');
  await fields.subject.fill(subject);
  await fields.body.fill('The figures follow.');
  await expect(compose.getByRole('button', { name: /^Send/ })).toBeEnabled();
  return { compose, fields };
}

test('a send that fails keeps the window and saves the draft, also when it was closed meanwhile', async ({ app }) => {
  const { compose, fields } = await readyToSend(app, 'Figures that do not go');
  // Saved once, so that what counts below are the edits made while the message is sent.
  await expect(compose.getByText('Saved encrypted', { exact: true })).toBeVisible({ timeout: 15_000 });
  const saves = () => app.bridge.callsOf('save_draft').length;
  const before = saves();
  const send = hangCommand(app.bridge, 'send_compose');
  await fields.body.press('ControlOrMeta+Enter');
  await expect.poll(() => send.asked.length).toBe(1);

  // The form takes no input meanwhile; an edit that still arrives counts, but nothing saves.
  const form = compose.locator('form.compose');
  await expect(form).toHaveJSProperty('inert', true);
  await compose.locator('#compose-text').evaluate((area) => {
    area.value += ' Soon.';
    area.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await compose.keyboard.press('Escape');
  await compose.waitForTimeout(3_500);
  expect(saves()).toBe(before);
  expect(app.bridge.callsOf('close_compose')).toHaveLength(0);

  send.finish('the key is locked');
  await expect(compose.getByRole('alert').filter({ hasText: 'the key is locked' })).toBeVisible();
  await expect(form).toHaveJSProperty('inert', false);
  await expect(fields.body).toBeFocused();
  // The window stays open, and the backend hears so; the edit saves now.
  await expect.poll(() => app.bridge.callsOf('close_compose').map((call) => call.args.close)).toEqual([false]);
  await expect.poll(() => app.bridge.callsOf('save_draft').at(-1).args.draft.body_markdown)
    .toBe('The figures follow. Soon.');
  await compose.keyboard.press('Escape');
  await app.bridge.waitForWindow(/^compose-/, { gone: true });
});

test('closing while the message is sent waits for it and saves no draft', async ({ app }) => {
  const { compose, fields } = await readyToSend(app, 'Figures that go');
  const send = hangCommand(app.bridge, 'send_compose');
  await fields.body.press('ControlOrMeta+Enter');
  await expect.poll(() => send.asked.length).toBe(1);
  const saves = app.bridge.callsOf('save_draft').length;
  await compose.keyboard.press('Escape');
  await compose.waitForTimeout(500);
  expect(app.bridge.callsOf('close_compose')).toHaveLength(0);

  send.finish();
  await app.bridge.waitForWindow(/^compose-/, { gone: true });
  await expect(app.main.getByText('Message queued for sending')).toBeVisible();
  expect(app.bridge.callsOf('save_draft')).toHaveLength(saves);
});

test('sending waits for the files being read; Escape of an input method closes nothing', async ({ app }) => {
  const { compose, fields } = await readyToSend(app, 'Figures attached');
  await compose.evaluate(() => {
    const read = Blob.prototype.arrayBuffer;
    Blob.prototype.arrayBuffer = async function slowly() {
      await new Promise((resolve) => { window.finishReading = resolve; });
      return read.call(this);
    };
  });
  await compose.locator('input.file-input').setInputFiles({
    name: 'daylight.csv', mimeType: 'text/csv', buffer: Buffer.from('level,lux\n2,340\n'),
  });
  const send = compose.getByRole('button', { name: /^Send/ });
  await expect(send).toBeDisabled();
  await expect(compose.getByText('Reading the attached files…')).toBeVisible();
  await fields.body.press('ControlOrMeta+Enter');

  await fields.body.evaluate((area) => {
    const event = new KeyboardEvent('keydown', { key: 'Escape', keyCode: 229, bubbles: true, cancelable: true });
    if (event.keyCode !== 229) Object.defineProperty(event, 'keyCode', { get: () => 229 });
    area.dispatchEvent(event);
  });
  await compose.waitForTimeout(500);
  expect(app.bridge.callsOf('send_compose')).toHaveLength(0);

  await compose.evaluate(() => window.finishReading());
  await expect(compose.getByText('daylight.csv')).toBeVisible();
  await expect(send).toBeEnabled();
  expect(app.bridge.callsOf('close_compose')).toHaveLength(0);
  await send.click();
  await app.bridge.waitForWindow(/^compose-/, { gone: true });
  expect(app.bridge.callsOf('send_compose')[0].args.draft.attachments).toHaveLength(1);
});

test('R while the next message loads does not answer the last one', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await openMessage(page, /revised floor plan/);
  const loading = hangCommand(app.bridge, 'get_message');
  await page.keyboard.press('j');
  await expect.poll(() => loading.asked.length).toBe(1);
  await page.keyboard.press('r');
  await page.waitForTimeout(500);
  expect(app.bridge.callsOf('reply_draft')).toHaveLength(0);

  loading.finish();
  const reader = page.getByRole('region', { name: 'Message', exact: true });
  await expect(reader.getByRole('heading', { level: 2 })).not.toContainText('revised floor plan');
  await page.keyboard.press('r');
  await expect.poll(() => app.bridge.callsOf('reply_draft').map((call) => call.args.id)).toEqual([loading.asked[0].id]);
});
