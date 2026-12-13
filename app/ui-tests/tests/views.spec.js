// Switching between mail, calendar and contacts, by shortcut and by click: no view may flash
// up on the way (a message list mounted and dropped at once panicked on its first frame), and
// no panic or error may reach the console (the fixture checks that after every test too).
import { test, expect } from '../support/fixtures.js';
import { mailbox, messageList, waitForInbox } from '../support/ui.js';

const contacts = (page) => page.getByRole('region', { name: 'Contacts' });
const calendar = (page) => page.getByRole('region', { name: 'Calendar' });

const views = {
  calendar: { key: 'Meta+2', button: 'Calendar', shown: calendar },
  contacts: { key: 'Meta+3', button: 'Contacts', shown: contacts },
};

/** Counts every message list the page mounts from now on. */
async function countMessageLists(page) {
  await page.evaluate(() => {
    window.__messageLists = 0;
    new MutationObserver((records) => {
      for (const record of records) {
        for (const node of record.addedNodes) {
          if (node.nodeType !== Node.ELEMENT_NODE) continue;
          if (node.matches('.message-list') || node.querySelector('.message-list')) {
            window.__messageLists += 1;
          }
        }
      }
    }).observe(document.body, { childList: true, subtree: true });
  });
}

/** Opens `view` by its shortcut or its sidebar button, then lets a few frames pass. */
async function open(app, view, by) {
  const page = app.main;
  const { key, button, shown } = views[view];
  if (by === 'key') await page.keyboard.press(key);
  else await page.getByRole('button', { name: button, exact: true }).click();
  await expect(shown(page)).toBeVisible();
  // A callback that outlives the view it came from runs on one of the next frames.
  await page.evaluate(() => new Promise((resolve) => {
    requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(resolve, 50)));
  }));
  expect(app.errors(), `errors after opening ${view} by ${by}`).toEqual([]);
}

for (const by of ['key', 'click']) {
  test(`calendar and contacts by ${by} never pass through the mail view`, async ({ app }) => {
    const page = app.main;
    await waitForInbox(page);
    await open(app, 'calendar', by);
    await countMessageLists(page);
    await open(app, 'contacts', by);
    await open(app, 'calendar', by);
    await open(app, 'contacts', by);
    expect(await page.evaluate(() => window.__messageLists), 'message lists mounted').toBe(0);

    // Back to mail and out again, the other way.
    await mailbox(page, 'Work', /^Inbox/).click();
    await expect(messageList(page)).toBeVisible();
    await open(app, 'contacts', by);
    await open(app, 'calendar', by);
    await open(app, 'contacts', by);
  });
}
