// Runs the demo app built with the `ui-bridge` feature (app/src-tauri/src/ui_bridge.rs) and
// talks to it over its stdin and stdout: commands go through the real Tauri IPC to the real
// command handlers, events come back. Its windows stay hidden; the browser shows the UI.
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { closeSync, existsSync, mkdirSync, openSync, readSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { repoRoot } from './paths.js';

const PREFIX = '@hermod-bridge ';

// Copied there by scripts/ui-test.sh from a build with `--features ui-bridge`.
const BINARY = join(repoRoot, 'target', 'ui-bridge', process.platform === 'win32' ? 'hermod.exe' : 'hermod');

/** Every app started, so none outlives the test run, whatever happens. */
const running = new Set();
process.on('exit', () => {
  for (const child of running) child.kill('SIGKILL');
});
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
  process.on(signal, () => {
    for (const child of running) child.kill('SIGKILL');
    process.exit(1);
  });
}

/**
 * What GTK and WebKitGTK need on Linux to start at all (the windows stay hidden): the display,
 * e.g. a private Xvfb, and the session bus. Unset on macOS.
 */
const DISPLAY_ENV = ['DISPLAY', 'WAYLAND_DISPLAY', 'XAUTHORITY', 'XDG_RUNTIME_DIR', 'DBUS_SESSION_BUS_ADDRESS'];
function displayEnv() {
  return Object.fromEntries(
    DISPLAY_ENV.filter((name) => process.env[name] !== undefined).map((name) => [name, process.env[name]]),
  );
}

let checked = false;
/** Whether `file` contains `text`, read in chunks (the debug app is over 100 MB). */
function contains(file, text) {
  const needle = Buffer.from(text);
  const chunk = Buffer.alloc(1 << 20);
  const descriptor = openSync(file, 'r');
  try {
    let carry = Buffer.alloc(0);
    for (;;) {
      const read = readSync(descriptor, chunk, 0, chunk.length, null);
      if (read === 0) return false;
      const window = Buffer.concat([carry, chunk.subarray(0, read)]);
      if (window.includes(needle)) return true;
      carry = window.subarray(window.length - needle.length);
    }
  } finally {
    closeSync(descriptor);
  }
}

/**
 * Refuses a binary without the bridge: any other build of the app opens its window on the
 * screen (and would wait for a dev server). The bridge build carries the line prefix.
 */
function checkBinary() {
  if (checked) return;
  if (!existsSync(BINARY) || !contains(BINARY, PREFIX)) {
    throw new Error(`${BINARY} is not a build with --features ui-bridge; run scripts/ui-test.sh`);
  }
  checked = true;
}

export class Bridge {
  #process;
  #next = 1;
  #pending = new Map();
  #eventHandlers = [];
  #windowWaiters = [];
  /** Why the app is gone, once it is. */
  #exited = null;
  #stopping = false;
  /** Every command the UI sent, in order: { window, cmd, args, ok?, error? }. */
  calls = [];
  windows = new Set();
  log = [];

  /** Starts the demo app on fresh throwaway directories under `dir`. */
  static async start({ dir, view = 'none', env = {} }) {
    checkBinary();
    const bridge = new Bridge();
    rmSync(dir, { recursive: true, force: true });
    const home = join(dir, 'home');
    mkdirSync(join(home, 'gnupg'), { recursive: true, mode: 0o700 });
    const binary = BINARY;
    bridge.#process = spawn(binary, [], {
      cwd: dir,
      env: {
        PATH: process.env.PATH,
        ...displayEnv(),
        HOME: home,
        TMPDIR: `${dir}/`,
        // Windows spells the temp directory TEMP/TMP (the demo's files and the tests' reads).
        TEMP: dir,
        TMP: dir,
        // Windows: WebView2 keeps its profile per app identifier, and one browser process serves
        // every app with the same one, so a test run would share (and, with the demo's theme
        // switch, change) the owner's real Hermod. Its own folder keeps it apart.
        WEBVIEW2_USER_DATA_FOLDER: join(home, 'webview2'),
        GNUPGHOME: join(home, 'gnupg'),
        HERMOD_DEMO: '1',
        HERMOD_DEMO_VIEW: view,
        ...env,
        // Never the owner's data, even if the demo guard failed.
        HERMOD_CONFIG: join(home, 'accounts.toml'),
        HERMOD_DATA_DIR: join(home, 'data'),
      },
      stdio: ['pipe', 'pipe', 'pipe'],
    });
    running.add(bridge.#process);
    // A write the app can no longer take (it quit, or is quitting): the pending calls fail
    // with the reason; an unhandled stream error would fail whichever test runs.
    bridge.#process.stdin.on('error', (error) => bridge.log.push(`bridge stdin: ${error.message}`));
    bridge.#process.on('exit', () => running.delete(bridge.#process));
    createInterface({ input: bridge.#process.stdout }).on('line', (line) => bridge.#line(line));
    createInterface({ input: bridge.#process.stderr }).on('line', (line) => bridge.log.push(line));
    bridge.#process.on('exit', (code, signal) => {
      bridge.#exited = `hermod exited (${signal ?? code}${bridge.#stopping ? ', stopped by the test' : ''})`;
      bridge.log.push(bridge.#exited);
      for (const { reject } of bridge.#pending.values()) {
        reject(new Error(`${bridge.#exited}: ${bridge.log.slice(-5).join(' | ')}`));
      }
      bridge.#pending.clear();
    });
    try {
      await bridge.waitForWindow('main');
    } catch (error) {
      bridge.#process.kill('SIGKILL');
      throw new Error(`${binary} did not start the UI bridge (built with --features ui-bridge?): ${bridge.log.slice(-5).join(' | ')}`, { cause: error });
    }
    return bridge;
  }

  #line(line) {
    if (!line.startsWith(PREFIX)) {
      this.log.push(line);
      return;
    }
    const message = JSON.parse(line.slice(PREFIX.length));
    if (message.windows) {
      this.windows = new Set(message.windows);
      for (const waiter of this.#windowWaiters.splice(0)) waiter();
    } else if (message.event || 'channel' in message) {
      // An event, or a message sent through a page's `Channel`: both go to that page.
      for (const handler of this.#eventHandlers) handler(message);
    } else if (message.id && this.#pending.has(message.id)) {
      const { resolve, record } = this.#pending.get(message.id);
      this.#pending.delete(message.id);
      if (record) {
        Object.assign(record, 'error' in message ? { error: message.error } : { ok: message.ok });
        record.ms = Date.now() - record.at;
      }
      resolve(message);
    } else {
      this.log.push(line);
    }
  }

  #send(request, record) {
    const id = this.#next++;
    // The pages stay open while the test's fixtures stop the app: their late calls fail here,
    // not as the stream's "write after end".
    if (this.#exited) return Promise.reject(new Error(`${this.#exited}: ${this.log.slice(-5).join(' | ')}`));
    if (this.#stopping) return Promise.reject(new Error('hermod is stopping'));
    return new Promise((resolve, reject) => {
      this.#pending.set(id, { resolve, reject, record });
      this.#process.stdin.write(`${JSON.stringify({ id, ...request })}\n`);
    });
  }

  /** Calls command `cmd` as window `window`; resolves to `{ ok }` or `{ error }`. */
  call(window, cmd, args) {
    const record = { window, cmd, args, at: Date.now() };
    this.calls.push(record);
    return this.#send({ window, cmd, args: args ?? {} }, record);
  }

  listen(window, event) {
    return this.#send({ window, listen: event });
  }

  onEvent(handler) {
    this.#eventHandlers.push(handler);
  }

  /** The calls of command `cmd` so far. */
  callsOf(cmd) {
    return this.calls.filter((call) => call.cmd === cmd);
  }

  /** Waits until a window whose label matches `pattern` exists (or, with `gone`, does not). */
  async waitForWindow(pattern, { gone = false, timeout = 30_000 } = {}) {
    const matches = () => {
      const found = [...this.windows].find((label) =>
        typeof pattern === 'string' ? label === pattern : pattern.test(label));
      return gone ? !found : found;
    };
    const deadline = Date.now() + timeout;
    while (!matches()) {
      if (Date.now() > deadline) throw new Error(`window ${pattern} ${gone ? 'still open' : 'not open'}: ${[...this.windows]}`);
      await new Promise((resolve) => {
        this.#windowWaiters.push(resolve);
        setTimeout(resolve, 250);
      });
    }
    return matches();
  }

  /** Quits the app (closing stdin) and waits for it, killing it if it hangs. */
  async stop() {
    const child = this.#process;
    if (child.exitCode !== null) return;
    const exited = new Promise((resolve) => child.once('exit', resolve));
    this.#stopping = true;
    child.stdin.end();
    const timer = setTimeout(() => child.kill('SIGKILL'), 10_000);
    await exited;
    clearTimeout(timer);
  }
}
