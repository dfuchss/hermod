// The `app` fixture: a fresh demo backend per test and the UI in the browser, with pages for
// the main window and every compose and message window the app opens.
import { test as base, expect } from '@playwright/test';
import { createHash } from 'node:crypto';
import { createReadStream, existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { extname, isAbsolute, join, normalize, relative } from 'node:path';
import { Bridge } from './bridge.js';
import { fakeTauri } from './fake-tauri.js';
import { distDir, outputDir, repoRoot } from './paths.js';

const TYPES = {
  '.html': 'text/html', '.js': 'text/javascript', '.wasm': 'application/wasm',
  '.css': 'text/css', '.svg': 'image/svg+xml', '.png': 'image/png', '.woff2': 'font/woff2',
  '.ico': 'image/x-icon', '.json': 'application/json',
};

/**
 * 10:00 in Berlin on the latest Wednesday up to today, as RFC 3339. Not a fixed date: the
 * engine expands events only for a window around the real time, so a pinned day would drop
 * out of it a year later.
 */
function lastWednesdayMorning() {
  const day = new Date();
  day.setUTCHours(12, 0, 0, 0);
  day.setUTCDate(day.getUTCDate() - ((day.getUTCDay() + 4) % 7));
  const offset = new Intl.DateTimeFormat('en-US', { timeZone: 'Europe/Berlin', timeZoneName: 'longOffset' })
    .formatToParts(day).find((part) => part.type === 'timeZoneName').value.replace('GMT', '');
  return `${day.toISOString().slice(0, 10)}T10:00:00${offset || '+00:00'}`;
}

/** The app's CSP from tauri.conf.json, with the hashes Tauri adds for inline scripts/styles. */
function contentSecurityPolicy() {
  const config = JSON.parse(readFileSync(join(repoRoot, 'app/src-tauri/tauri.conf.json'), 'utf8'));
  const html = readFileSync(join(distDir, 'index.html'), 'utf8');
  const hashes = (tag) => [...html.matchAll(new RegExp(`<${tag}[^>]*>([\\s\\S]*?)</${tag}>`, 'g'))]
    .filter((match) => match[1].trim())
    .map((match) => `'sha256-${createHash('sha256').update(match[1]).digest('base64')}'`)
    .join(' ');
  return config.app.security.csp
    .replace("script-src 'self'", `script-src 'self' ${hashes('script')}`)
    .replace("style-src 'self'", `style-src 'self' ${hashes('style')}`);
}

/**
 * The file under `root` that the URL path `urlPath` names, or null if it names something
 * outside `root` (`..`, or a sibling directory that merely starts with root's name).
 */
export function servedFile(root, urlPath) {
  const file = normalize(join(root, urlPath === '/' ? 'index.html' : decodeURIComponent(urlPath)));
  const inside = relative(root, file);
  return inside && !inside.startsWith('..') && !isAbsolute(inside) ? file : null;
}

/**
 * Serves app/ui/dist on a loopback port, streamed (the wasm is large, too much to hand
 * through Playwright's routing), with the app's CSP on the page.
 */
async function startServer() {
  const csp = contentSecurityPolicy();
  const server = createServer((request, response) => {
    const path = new URL(request.url, 'http://localhost').pathname;
    const file = servedFile(distDir, path);
    if (file === null || !existsSync(file) || !statSync(file).isFile()) {
      response.writeHead(404).end('not found');
      return;
    }
    // With its length (not chunked): WebKit checks trunk's `integrity` hashes against the
    // body, and under load a chunked wasm failed that check ("Expected content length 0").
    const headers = {
      'content-type': TYPES[extname(file)] ?? 'application/octet-stream',
      'content-length': statSync(file).size,
      'cache-control': 'no-store',
    };
    if (extname(file) === '.html') headers['content-security-policy'] = csp;
    response.writeHead(200, headers);
    createReadStream(file).pipe(response);
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  return server;
}

/** Nothing but the UI may load: remote images and the like must go through the app. */
async function isolate(context, origin) {
  await context.route((url) => !url.href.startsWith(origin) && /^https?:/.test(url.protocol), (route) => route.abort());
}

/** Opens a page that plays window `label` of the app. */
export async function openWindow(context, bridge, label, origin) {
  const page = await context.newPage();
  page.on('pageerror', (error) => bridge.log.push(`[${label}] page error: ${error.message}`));
  page.on('console', (message) => {
    // WebKit's own line for every refused style; the app's are reported with their source.
    if (message.text().startsWith('Refused to apply a stylesheet')) return;
    // Playwright's own scripts, refused by the sandbox of the HTML mail frame (which the
    // reader test checks holds no script of its own).
    if (message.text().startsWith("Blocked script execution in 'about:srcdoc'")) return;
    if (message.type() === 'error') bridge.log.push(`[${label}] console: ${message.text()}`);
  });
  await page.exposeBinding('__hermodInvoke', (_source, cmd, args) => bridge.call(label, cmd, args));
  await page.exposeBinding('__hermodListen', (_source, event) => bridge.listen(label, event));
  await page.addInitScript(fakeTauri, label);
  bridge.onEvent((message) => {
    if (message.window !== label || page.isClosed()) return;
    const delivered = 'channel' in message
      ? page.evaluate(
        ({ channel, index, message: data }) => window.__TAURI_INTERNALS__.runCallback(channel, { message: data, index }),
        message,
      )
      : page.evaluate(([name, data]) => window.__hermodEmit?.(name, data), [message.event, message.payload]);
    delivered.catch(() => {});
  });
  await page.goto(`${origin}/index.html`);
  // The wasm is large: compiling it takes a while, more on a busy machine. Wait
  // until the app has mounted, so a test's own timeouts measure the app, not the load.
  await page.waitForFunction(() => document.body.childElementCount > 0, null, { timeout: 60_000 });
  return page;
}

/** Saves a screenshot of `page` (or `target`) in the light and the dark theme. */
export async function shoot(page, name, target = page) {
  const dir = join(outputDir, 'screenshots');
  mkdirSync(dir, { recursive: true });
  for (const scheme of ['light', 'dark']) {
    await page.emulateMedia({ colorScheme: scheme });
    await page.waitForTimeout(150);
    // `caret: 'initial'`: hiding the caret injects a style the app's CSP refuses (and logs).
    await target.screenshot({ path: join(dir, `${name}-${scheme}.png`), caret: 'initial' });
  }
  await page.emulateMedia({ colorScheme: 'light' });
}

export const test = base.extend({
  /** The origin the UI is served from, one server per worker. */
  origin: [async ({}, use) => {
    const server = await startServer();
    await use(`http://127.0.0.1:${server.address().port}`);
    await new Promise((resolve) => server.close(resolve));
  }, { scope: 'worker' }],
  /** `HERMOD_DEMO_VIEW`: `none` (the inbox, nothing selected), `welcome` (no accounts), ... */
  view: ['none', { option: true }],
  /** More environment for the demo app, e.g. `HERMOD_DEMO_SITE_LOG`. */
  demoEnv: [{}, { option: true }],
  /**
   * The instant the test runs at, for the demo data (`HERMOD_DEMO_NOW`) and the browser's
   * clock alike, so no test depends on the day or the hour it runs: a Wednesday morning.
   */
  now: [lastWednesdayMorning(), { option: true }],
  bridge: async ({ view, demoEnv, now, timezoneId, locale }, use, testInfo) => {
    const dir = join(outputDir, 'run', testInfo.testId);
    // The demo places events in its local time zone: the browser's. Dates are written in the
    // browser's locale, not the test machine's regional format.
    const env = {
      HERMOD_DEMO_NOW: now,
      ...(timezoneId ? { TZ: timezoneId } : {}),
      ...(locale ? { HERMOD_LOCALE: locale } : {}),
      ...demoEnv,
    };
    const bridge = await Bridge.start({ dir, view, env });
    await use(bridge);
    await bridge.stop();
    // Kept with the test's other output (and in the report) for a look at what happened.
    mkdirSync(testInfo.outputDir, { recursive: true });
    writeFileSync(join(testInfo.outputDir, 'hermod.log'), bridge.log.join('\n'));
    writeFileSync(join(testInfo.outputDir, 'commands.json'), JSON.stringify(bridge.calls, null, 1));
    if (testInfo.status !== testInfo.expectedStatus) {
      await testInfo.attach('hermod log', { path: join(testInfo.outputDir, 'hermod.log') });
      await testInfo.attach('commands', { path: join(testInfo.outputDir, 'commands.json') });
    }
  },
  app: async ({ context, bridge, origin, now }, use) => {
    await isolate(context, origin);
    // The clock starts at `now` and runs on from there (timers fire as usual).
    await context.clock.install({ time: new Date(now) });
    const main = await openWindow(context, bridge, 'main', origin);
    const composes = new Map();
    const app = {
      main,
      bridge,
      /** The page of the compose window the app opened (the newest, or `label`). */
      async compose(label) {
        const found = await bridge.waitForWindow(label ?? /^compose-/);
        if (!composes.has(found)) composes.set(found, await openWindow(context, bridge, found, origin));
        return composes.get(found);
      },
      /** The page of the message window the app opened (the first, or `label`). */
      async message(label) {
        const found = await bridge.waitForWindow(label ?? /^message-/);
        if (!composes.has(found)) composes.set(found, await openWindow(context, bridge, found, origin));
        return composes.get(found);
      },
      /** Errors the pages logged so far. */
      errors: () => bridge.log.filter((line) => /page error|console:/.test(line)),
    };
    await use(app);
    expect(app.errors(), 'errors in the pages').toEqual([]);
  },
});

export { expect };
