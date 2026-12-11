// Printing a message: the print view holds the headers and the body as shown, the print
// stylesheet hides the app around it, and the backend's print call (stubbed by the bridge: no
// print dialog on the test machine) is requested. Nothing remote loads for it.
import { test, expect, shoot } from '../support/fixtures.js';
import { mailbox, openMessage, reader, waitForInbox } from '../support/ui.js';

test('print: the open message, from the toolbar and with Cmd+P, text and HTML', async ({ app }) => {
  const page = app.main;
  const remote = [];
  page.on('request', (request) => {
    if (/^https?:/.test(request.url()) && !/^https?:\/\/(127\.0\.0\.1|localhost)[:/]/.test(request.url())) {
      remote.push(request.url());
    }
  });
  await waitForInbox(page);
  await openMessage(page, /revised floor plan/);
  const printView = page.locator('.print-view');
  // On screen the print view is not there.
  await expect(printView).toBeHidden();

  await reader(page).getByRole('button', { name: 'Print' }).click();
  await expect.poll(() => app.bridge.callsOf('print_message').length).toBe(1);
  await expect.poll(() => 'ok' in app.bridge.callsOf('print_message')[0]).toBe(true);
  expect(app.bridge.callsOf('print_message')[0].error).toBeUndefined();
  await expect(printView.locator('.print-subject')).toContainText('revised floor plan');
  const headers = printView.locator('.print-headers');
  await expect(headers).toContainText('From:');
  await expect(headers).toContainText('mara@larkspur.example');
  await expect(headers).toContainText('To:');
  await expect(headers).toContainText('Date:');
  const shownText = await reader(page).locator('pre.body').textContent();
  await expect(printView.locator('pre.print-body')).toHaveText(shownText);

  // On paper: only the print view.
  await page.emulateMedia({ media: 'print' });
  await expect(printView).toBeVisible();
  await expect(page.locator('main.panes')).toBeHidden();
  await shoot(page, 'print-text');
  await page.emulateMedia({ media: 'screen' });
  await expect(printView).toBeHidden();

  // Cmd+P prints too, the message now open; never the webview's own printing.
  await mailbox(page, 'Personal', /^Inbox/).click();
  await openMessage(page, /Tidewater Dispatch/);
  // The message left, its printout is gone from the page too.
  await expect(printView.locator('.print-subject')).toHaveCount(0);
  await expect(printView).toBeEmpty();
  const message = reader(page);
  await message.getByRole('group', { name: 'Show the message as' }).getByRole('button', { name: 'HTML' }).click();
  await expect(message.locator('iframe[title="Message as HTML"]')).toBeVisible();
  await page.keyboard.press('Meta+p');
  await expect.poll(() => app.bridge.callsOf('print_message').length).toBe(2);
  await expect(printView.locator('.print-subject')).toContainText('Tidewater Dispatch');
  await expect(printView.locator('.print-headers')).toContainText('dispatch@tidewater-bikes.example');
  // The HTML as the frame shows it, in its own shadow root, without the text version.
  const html = printView.locator('.print-html');
  await expect(html.locator('h1', { hasText: 'Winter routes worth the cold' })).toBeAttached();
  await expect(printView.locator('pre.print-body')).toHaveCount(0);
  const scripts = await html.evaluate((host) => host.shadowRoot.querySelectorAll('script, style, link, iframe').length);
  expect(scripts).toBe(0);
  await page.emulateMedia({ media: 'print' });
  await shoot(page, 'print-html');
  await page.emulateMedia({ media: 'screen' });
  // Remote images were neither asked for nor loaded.
  expect(app.bridge.callsOf('load_remote_images')).toHaveLength(0);
  expect(remote).toEqual([]);

  // Leaving the printed message takes the HTML printout out of the DOM as well.
  await mailbox(page, 'Work', /^Inbox/).click();
  await openMessage(page, /revised floor plan/);
  await expect(printView.locator('.print-html')).toHaveCount(0);
  await expect(printView).toBeEmpty();
});
