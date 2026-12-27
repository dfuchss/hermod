// The calendar's month view and the setting for the view the calendar opens in.
import { test, expect, shoot } from '../support/fixtures.js';
import { dialog, waitForInbox } from '../support/ui.js';

const calendar = (page) => page.getByRole('region', { name: 'Calendar' });
const views = (page) => calendar(page).getByRole('group', { name: 'View' });
const days = (page) => calendar(page).locator('.month-day');
const title = (page, name) => calendar(page).getByRole('heading', { level: 1, name });

/** A day's accessible name; WebKit on macOS writes `Mon, 1 March 2027`, its ICU on Linux `Mon 1 March 2027`. */
const day = (weekday, date, prefix = '') => new RegExp(`^${prefix.replace('+', '\\+')}${weekday},? ${date}$`);

/** A week's title in March 2027: `8 – 14 March 2027` on macOS, `8–14 March 2027` on Linux. */
const range = (from, to) => new RegExp(`^${from} ?– ?${to} March 2027$`);

// A fixed Wednesday, 10 March 2027: March has five weeks from Monday 1 March to Sunday 4 April.
// The demo's calendars around it: a stand-up every weekday at 09:30, four events on Thursday
// 11 March, Hana's birthday (all day) on the 15th, the Studio offsite (two all-day days) on the
// 18th and 19th, Dentist on the 14th.
// The demo places its events in the time zone it runs in, the browser's: pinned here, so the
// times in the chips never depend on the machine (the fixtures hand it to the demo as TZ).
test.use({ now: '2027-03-10T10:00:00+01:00', timezoneId: 'Europe/Berlin' });

async function openCalendar(page) {
  await waitForInbox(page);
  await page.getByRole('button', { name: 'Calendar' }).click();
  await expect(calendar(page)).toBeVisible();
}

test('month: the grid, chips, today, dimmed neighbours', async ({ app }) => {
  const page = app.main;
  await openCalendar(page);
  // The default view is the week.
  await expect(views(page).getByRole('button', { name: 'Week' })).toHaveAttribute('aria-pressed', 'true');
  await views(page).getByRole('button', { name: 'Month' }).click();
  await expect(views(page).getByRole('button', { name: 'Month' })).toHaveAttribute('aria-pressed', 'true');
  await expect(title(page, 'March 2027')).toBeVisible();

  // Five weeks from Monday; 1-4 April are the next month's, dimmed.
  await expect(days(page)).toHaveCount(35);
  await expect(calendar(page).getByRole('table', { name: 'Month' })).toBeVisible();
  await expect(calendar(page).getByRole('columnheader', { name: 'Monday' })).toHaveText('Mon');
  await expect(calendar(page).locator('[role=row]')).toHaveCount(6);
  await expect(calendar(page).locator('[role=cell]')).toHaveCount(35);
  await expect(calendar(page).locator('.month-day-head')).toHaveText(['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun']);
  await expect(days(page).first().getByRole('button', { name: day('Mon', '1 March 2027') })).toBeVisible();
  await expect(calendar(page).locator('.month-day.outside')).toHaveCount(4);
  await expect(days(page).first()).not.toHaveClass(/outside/);
  await expect(days(page).last()).toHaveClass(/outside/);

  // Today is marked; its chip has the time and the calendar's colour.
  const today = calendar(page).locator('.month-day.today');
  await expect(today).toHaveCount(1);
  await expect(today).toHaveAttribute('aria-current', 'date');
  await expect(calendar(page).locator('.month-day[aria-current]')).toHaveCount(1);
  await expect(today.getByRole('button', { name: day('Wed', '10 March 2027') })).toBeVisible();
  const standup = today.locator('.month-chip').filter({ hasText: 'Team stand-up' });
  await expect(standup.locator('.month-chip-time')).toHaveText('09:30');
  await expect(standup).toHaveAttribute('style', /--calendar-color: #e9a23b/i);
  await expect(today.locator('.month-chip.cancelled')).toHaveCount(1);

  // All-day events show the title only, and one over several days is one bar over them.
  const birthday = days(page).nth(14).locator('.month-chip').filter({ hasText: "Hana's birthday" });
  await expect(birthday).toHaveCount(1);
  await expect(birthday.locator('.month-chip-time')).toHaveCount(0);
  const offsite = calendar(page).locator('.month-chip').filter({ hasText: 'Studio offsite' });
  await expect(offsite).toHaveCount(1);
  await expect(offsite).toHaveClass(/event-bar/);
  await expect(offsite).toHaveAttribute('style', /--days: 2/);
  const bar = await offsite.boundingBox();
  const last = await days(page).nth(18).boundingBox();
  expect(bar.x + bar.width).toBeGreaterThan(last.x + last.width / 2);
  await shoot(page, 'calendar-month');
});

test('month: a crowded day, day numbers and events lead to the week and the editor', async ({ app }) => {
  const page = app.main;
  // A day holds as many lines as fit its cell, so the count depends on the window and the
  // platform's fonts (at 800 px a row can hold all four). 600 px keeps the rows at their
  // least height (96 px), which holds three lines below the day number with any font.
  await page.setViewportSize({ width: 1280, height: 600 });
  await openCalendar(page);
  await views(page).getByRole('button', { name: 'Month' }).click();

  // Thursday 11 March has four events: two chips, and the rest behind "+2 more".
  const thursday = days(page).nth(10);
  await expect(thursday.locator('.month-chip')).toHaveCount(2);
  await expect(thursday.getByRole('button', { name: day('Thu', '11 March 2027', '+2 more, ') })).toBeVisible();
  await thursday.getByRole('button', { name: '+2 more' }).click();
  await expect(views(page).getByRole('button', { name: 'Week' })).toHaveAttribute('aria-pressed', 'true');
  await expect(title(page, range(8, 14))).toBeVisible();
  await expect(calendar(page).locator('.week-column')).toHaveCount(7);
  await expect(dialog(page)).toHaveCount(0);

  // The day's number does the same.
  await page.keyboard.press('m');
  await days(page).nth(14).getByRole('button', { name: day('Mon', '15 March 2027') }).click();
  await expect(title(page, range(15, 21))).toBeVisible();
  await expect(calendar(page).locator('.week-column')).toHaveCount(7);

  // An event opens in the editor, by click and by Enter.
  await page.keyboard.press('m');
  const dentist = days(page).nth(13).locator('.month-chip').filter({ hasText: 'Dentist' });
  await dentist.click();
  await expect(dialog(page).getByRole('textbox', { name: 'Title' })).toHaveValue('Dentist');
  await page.keyboard.press('Escape');
  await expect(dialog(page)).toHaveCount(0);
  for (const key of ['Enter', 'Space']) {
    await dentist.focus();
    await page.keyboard.press(key);
    await expect(dialog(page).getByRole('textbox', { name: 'Title' })).toHaveValue('Dentist');
    await page.keyboard.press('Escape');
    await expect(dialog(page)).toHaveCount(0);
  }

  // A free spot of a day creates an event there at nine.
  await days(page).nth(8).click({ position: { x: 10, y: 85 } });
  await expect(dialog(page).getByRole('textbox', { name: 'Title' })).toBeVisible();
  await expect(dialog(page).getByRole('textbox', { name: 'Start date', exact: true })).toHaveValue('09/03/2027');
  await expect(dialog(page).getByRole('textbox', { name: 'Start time', exact: true })).toHaveValue('09:00');
});

test('month: the editor writes dates and times in the regional format, with a calendar', async ({ app }) => {
  const page = app.main;
  await openCalendar(page);
  await page.keyboard.press('m');
  await days(page).nth(8).click({ position: { x: 10, y: 85 } });
  const editor = dialog(page);
  const field = (name) => editor.getByRole('textbox', { name, exact: true });
  // en-GB: day first and a 24-hour clock, whatever language the web view itself has.
  await expect(field('Start date')).toHaveValue('09/03/2027');
  await expect(field('Start time')).toHaveValue('09:00');
  await expect(field('End time')).toHaveValue('10:00');

  // A time typed with either clock is written back in 24 hours; the end keeps the length.
  await field('Start time').fill('4:05 pm');
  await field('Start time').press('Tab');
  await expect(field('Start time')).toHaveValue('16:05');
  await expect(field('End time')).toHaveValue('17:05');
  await field('Start time').press('ArrowUp');
  await expect(field('Start time')).toHaveValue('16:15');
  await expect(field('End time')).toHaveValue('17:15');

  // A date is read day first.
  await field('End date').fill('12.3.27');
  await field('End date').press('Tab');
  await expect(field('End date')).toHaveValue('12/03/2027');

  // The calendar picks a day by click; the end moves with the start.
  const open = editor.getByRole('button', { name: 'Choose start date' });
  const picker = editor.getByRole('dialog', { name: 'Start date' });
  await open.click();
  await expect(picker.getByText('March 2027')).toBeVisible();
  await expect(picker.getByRole('gridcell', { selected: true })).toHaveAccessibleName(day('Tue', '9 March 2027'));
  await picker.getByRole('gridcell', { name: day('Thu', '11 March 2027') }).click();
  await expect(picker).toHaveCount(0);
  await expect(field('Start date')).toHaveValue('11/03/2027');
  await expect(field('End date')).toHaveValue('14/03/2027');

  // And by keys: arrows, Page Down for the next month, Enter; Escape closes only the calendar.
  await open.click();
  await expect(picker.getByRole('gridcell', { name: day('Thu', '11 March 2027') })).toBeFocused();
  await page.keyboard.press('ArrowRight');
  await page.keyboard.press('PageDown');
  await expect(picker.getByText('April 2027')).toBeVisible();
  await page.keyboard.press('Enter');
  await expect(field('Start date')).toHaveValue('12/04/2027');
  await expect(field('Start date')).toBeFocused();
  await open.click();
  await expect(picker).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(picker).toHaveCount(0);
  await expect(editor.getByRole('textbox', { name: 'Title' })).toBeVisible();

  // Tab leaves the calendar after the focused day instead of walking through every day.
  await open.click();
  await expect(picker.getByRole('gridcell', { name: day('Mon', '12 April 2027') })).toBeFocused();
  await page.keyboard.press('Tab');
  await expect(picker).toHaveCount(0);

  // A date typed and not yet taken: the calendar opens on it.
  await field('Start date').fill('15.6.27');
  await open.click();
  await expect(picker.getByText('June 2027')).toBeVisible();
  await expect(picker.getByRole('gridcell', { name: day('Tue', '15 June 2027') })).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(field('Start date')).toHaveValue('15/06/2027');
});

test('week: an event over several days is one bar, the list counts its days', async ({ app }) => {
  const page = app.main;
  await openCalendar(page);
  await page.keyboard.press('j');
  await expect(title(page, range(15, 21))).toBeVisible();
  const offsite = calendar(page).locator('.week-chip').filter({ hasText: 'Studio offsite' });
  await expect(offsite).toHaveCount(1);
  await expect(offsite).toHaveAttribute('style', /--days: 2/);
  await expect(offsite).toHaveAccessibleName(/^Studio offsite Thu,? 18 March 2027 – Fri,? 19 March 2027, all day, ./);
  await offsite.focus();
  await page.keyboard.press('Space');
  await expect(dialog(page).getByRole('textbox', { name: 'Title' })).toHaveValue('Studio offsite');
  await page.keyboard.press('Escape');
  await expect(dialog(page)).toHaveCount(0);

  await page.keyboard.press('t');
  await page.keyboard.press('l');
  const rows = calendar(page).locator('.agenda-item').filter({ hasText: 'Studio offsite' });
  await expect(rows.locator('.agenda-day-count')).toHaveText(['Day 1 of 2', 'Day 2 of 2']);
});

test('week: opens with now in view, keeps its place, points to events out of view', async ({ app }) => {
  const page = app.main;
  await page.setViewportSize({ width: 1000, height: 560 });
  await openCalendar(page);
  const scroller = calendar(page).locator('.week-scroll');
  const top = () => scroller.evaluate((element) => element.scrollTop);
  await expect(calendar(page).locator('.week-now')).toBeInViewport();
  await expect(calendar(page).locator('.week-hour').nth(8)).toHaveText('09:00');

  // The next week shows the same hours.
  await scroller.evaluate((element) => { element.scrollTop = 600; });
  const before = await top();
  await page.keyboard.press('j');
  await expect(title(page, range(15, 21))).toBeVisible();
  expect(Math.abs((await top()) - before)).toBeLessThan(40);
  await page.keyboard.press('k');
  await expect(title(page, range(8, 14))).toBeVisible();

  // The morning's stand-up is above: the hint scrolls to the nearest event and focuses it.
  await scroller.evaluate((element) => { element.scrollTop = element.scrollHeight; });
  const hint = calendar(page).getByRole('button', { name: /earlier events?, Mon,? 8 March 2027$/ });
  await hint.click();
  await expect(calendar(page).locator('.week-column').first().locator('.week-event:focus')).toBeInViewport();
});

test('month: keys move by month, M, W, L and T switch views', async ({ app }) => {
  const page = app.main;
  await openCalendar(page);
  await page.keyboard.press('m');
  await expect(title(page, 'March 2027')).toBeVisible();
  await page.keyboard.press('j');
  await expect(title(page, 'April 2027')).toBeVisible();
  await page.keyboard.press('ArrowRight');
  await expect(title(page, 'May 2027')).toBeVisible();
  // May 2027 starts on a Saturday and ends on a Monday: six weeks from 26 April.
  await expect(days(page)).toHaveCount(42);
  await page.keyboard.press('k');
  await page.keyboard.press('ArrowLeft');
  await page.keyboard.press('ArrowLeft');
  await expect(title(page, 'February 2027')).toBeVisible();
  await expect(days(page)).toHaveCount(28);
  await page.keyboard.press('t');
  await expect(title(page, 'March 2027')).toBeVisible();
  await expect(calendar(page).locator('.month-day.today')).toHaveCount(1);
  await page.keyboard.press('w');
  await expect(calendar(page).locator('.week-column')).toHaveCount(7);
  await page.keyboard.press('l');
  await expect(views(page).getByRole('button', { name: 'List' })).toHaveAttribute('aria-pressed', 'true');
  await page.keyboard.press('Escape');
  await expect(calendar(page)).toHaveCount(0);
});

test('month: small windows keep the grid usable', async ({ app }) => {
  const page = app.main;
  await page.setViewportSize({ width: 640, height: 600 });
  await openCalendar(page);
  await views(page).getByRole('button', { name: 'Month' }).click();
  await expect(days(page)).toHaveCount(35);
  // Seven columns fit the window; the grid scrolls, the page does not.
  const box = await calendar(page).locator('.month-grid').boundingBox();
  expect(box.width).toBeLessThanOrEqual(640);
  await expect(calendar(page).locator('.month-chip-time').first()).toBeHidden();
  await expect(calendar(page).locator('.month-chip').first()).toBeVisible();
  await shoot(page, 'calendar-month-small');
});

test('settings: the calendar opens in the chosen view, switching views does not change it', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('ControlOrMeta+,');
  const settings = page.getByRole('region', { name: 'Settings' });
  await expect(settings).toBeVisible();
  await settings.getByRole('navigation', { name: 'Settings sections' }).getByRole('button', { name: 'General' }).click();
  const choice = (name) => settings.getByRole('button', { name, exact: true });
  await expect(choice('Week')).toHaveAttribute('aria-pressed', 'true');
  await choice('Month').click();
  await expect(choice('Month')).toHaveAttribute('aria-pressed', 'true');
  expect(app.bridge.callsOf('set_general_settings').at(-1).args.settings.calendar_view).toBe('month');
  await shoot(page, 'settings-calendar-view');
  await settings.getByRole('button', { name: 'Close settings' }).click();

  await page.getByRole('button', { name: 'Calendar' }).click();
  await expect(calendar(page)).toBeVisible();
  await expect(views(page).getByRole('button', { name: 'Month' })).toHaveAttribute('aria-pressed', 'true');
  await expect(days(page)).toHaveCount(35);

  // A view chosen in the calendar is for this visit: the setting stays, and is not saved again.
  const saved = app.bridge.callsOf('set_general_settings').length;
  await views(page).getByRole('button', { name: 'List' }).click();
  await page.keyboard.press('Escape');
  await expect(calendar(page)).toHaveCount(0);
  await page.getByRole('button', { name: 'Calendar' }).click();
  await expect(views(page).getByRole('button', { name: 'Month' })).toHaveAttribute('aria-pressed', 'true');
  expect(app.bridge.callsOf('set_general_settings').length).toBe(saved);

  // The List choice opens the list.
  await page.keyboard.press('ControlOrMeta+,');
  await choice('List').click();
  await settings.getByRole('button', { name: 'Close settings' }).click();
  await page.getByRole('button', { name: 'Calendar' }).click();
  await expect(views(page).getByRole('button', { name: 'List' })).toHaveAttribute('aria-pressed', 'true');
});

test('the calendars are a titled row under the toolbar, in every window width', async ({ app }) => {
  const page = app.main;
  await waitForInbox(page);
  await page.keyboard.press('Meta+2');
  const calendar = page.getByRole('region', { name: 'Calendar' });
  await expect(calendar).toBeVisible();
  const bar = calendar.getByRole('group', { name: 'Calendars' });
  await expect(bar).toBeVisible();
  await expect(bar.getByText('Calendars', { exact: true })).toBeVisible();
  await expect(bar.getByRole('listitem')).toHaveText(['Personal', 'Rowing club', 'Work']);
  // Under the toolbar, above the days.
  const toolbar = await calendar.locator('.agenda-toolbar').boundingBox();
  const row = await bar.boundingBox();
  expect(row.y).toBeGreaterThanOrEqual(toolbar.y + toolbar.height - 1);
  await page.mouse.move(1, 1);
  await shoot(page, 'calendar-bar');
  // Narrow windows keep it (it used to vanish below 1100 px).
  await page.setViewportSize({ width: 900, height: 700 });
  await expect(bar).toBeVisible();
});

test('events in the week and the list open with Enter and Space', async ({ app }) => {
  const page = app.main;
  await openCalendar(page);
  for (const [view, item] of [['l', '.agenda-item'], ['w', '.week-event']]) {
    await page.keyboard.press(view);
    const dentist = calendar(page).locator(item).filter({ hasText: 'Dentist' }).first();
    for (const key of ['Enter', 'Space']) {
      await dentist.focus();
      await page.keyboard.press(key);
      await expect(dialog(page).getByRole('textbox', { name: 'Title' })).toHaveValue('Dentist');
      await page.keyboard.press('Escape');
      await expect(dialog(page)).toHaveCount(0);
    }
  }
});

test('the week keeps its scroll position when the events load again', async ({ app }) => {
  const page = app.main;
  await openCalendar(page);
  const scrollTop = () => calendar(page).locator('.week-scroll').evaluate((element) => element.scrollTop);
  // It opens at 07:00, with room for the label.
  await expect.poll(scrollTop).toBe(7 * 44 - 10);
  await calendar(page).locator('.week-scroll').evaluate((element) => { element.scrollTop = 100; });
  await page.keyboard.press('n');
  await dialog(page).getByRole('textbox', { name: 'Title' }).fill('Site walk');
  await dialog(page).getByRole('button', { name: 'Save' }).click();
  await expect(calendar(page).locator('.week-event').filter({ hasText: 'Site walk' })).toHaveCount(1);
  await expect.poll(scrollTop).toBe(100);
  // Also after a look at another view.
  await page.keyboard.press('l');
  await expect(calendar(page).locator('.agenda-list')).toBeVisible();
  await page.keyboard.press('w');
  await expect.poll(scrollTop).toBe(100);
});

test('switching between this event and all events asks before it drops changes', async ({ app }) => {
  const page = app.main;
  await openCalendar(page);
  await calendar(page).locator('.week-event').filter({ hasText: 'Team stand-up' }).first().click();
  const editor = dialog(page);
  const scope = editor.getByRole('group', { name: 'Change', exact: true });
  const one = scope.getByRole('button', { name: 'This event' });
  const all = scope.getByRole('button', { name: 'All events' });
  const question = editor.getByText('Switching discards your changes');
  const title = editor.getByRole('textbox', { name: 'Title' });
  await expect(one).toHaveAttribute('aria-pressed', 'true');

  // Nothing typed: it switches at once.
  await all.click();
  await expect(editor.getByRole('combobox', { name: 'Repeat' }).first()).toBeVisible();
  await expect(question).toHaveCount(0);

  await title.fill('Changed');
  await one.click();
  await expect(question).toBeVisible();
  await shoot(page, 'calendar-scope-question');
  await editor.getByRole('button', { name: 'Keep editing' }).click();
  await expect(question).toHaveCount(0);
  await expect(title).toHaveValue('Changed');
  await expect(all).toHaveAttribute('aria-pressed', 'true');

  await one.click();
  await editor.getByRole('button', { name: 'Discard changes' }).click();
  await expect(one).toHaveAttribute('aria-pressed', 'true');
  await expect(title).toHaveValue('Team stand-up');
  await expect(question).toHaveCount(0);
});

test.describe('with a 12-hour clock', () => {
  test.use({ locale: 'en-US' });

  test('the week labels its hours in the regional format', async ({ app }) => {
    const page = app.main;
    await openCalendar(page);
    await expect(calendar(page).locator('.week-hour').nth(11)).toHaveText(/^12\sPM$/);
    await shoot(page, 'calendar-week-12-hour');
  });
});
