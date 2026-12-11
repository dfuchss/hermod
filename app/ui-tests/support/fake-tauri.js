// Injected before the app loads: the `window.__TAURI__` the UI expects (withGlobalTauri),
// forwarding `invoke` and `listen` to the test runner, which hands them to the bridge.
// Runs in the page; `label` is the window label this page plays.
export function fakeTauri(label) {
  const handlers = new Map();
  const listening = new Set();
  // Tauri v2's callback registry: a random id per callback, `runCallback` calls it.
  const callbacks = new Map();
  window.__TAURI_INTERNALS__ = {
    transformCallback(callback, once = false) {
      const id = window.crypto.getRandomValues(new Uint32Array(1))[0];
      callbacks.set(id, (data) => {
        if (once) callbacks.delete(id);
        return callback?.(data);
      });
      return id;
    },
    unregisterCallback: (id) => callbacks.delete(id),
    runCallback(id, data) {
      const callback = callbacks.get(id);
      if (callback) callback(data);
      else console.warn(`[TAURI] Couldn't find callback id ${id}`);
    },
  };
  /**
   * Tauri v2's `Channel`: the backend sends `{ message, index }` to its callback id; messages
   * reach `onmessage` in index order; it goes to a command as `__CHANNEL__:<id>`.
   */
  class Channel {
    #onmessage;
    #next = 0;
    #early = new Map();
    constructor(onmessage) {
      this.#onmessage = onmessage ?? (() => {});
      this.id = window.__TAURI_INTERNALS__.transformCallback(({ message, index }) => {
        if (index !== this.#next) {
          this.#early.set(index, message);
          return;
        }
        this.#onmessage(message);
        this.#next += 1;
        while (this.#early.has(this.#next)) {
          const early = this.#early.get(this.#next);
          this.#early.delete(this.#next);
          this.#onmessage(early);
          this.#next += 1;
        }
      });
    }
    set onmessage(handler) { this.#onmessage = handler; }
    get onmessage() { return this.#onmessage; }
    toJSON() { return `__CHANNEL__:${this.id}`; }
  }
  window.__TAURI__ = {
    core: {
      Channel,
      async invoke(cmd, args) {
        // Through JSON, as Tauri sends them: a Channel becomes its `__CHANNEL__:<id>`.
        const answer = await window.__hermodInvoke(cmd, JSON.parse(JSON.stringify(args ?? {})));
        if ('error' in answer) throw answer.error;
        return answer.ok;
      },
    },
    event: {
      async listen(event, handler) {
        if (!handlers.has(event)) handlers.set(event, new Set());
        handlers.get(event).add(handler);
        if (!listening.has(event)) {
          listening.add(event);
          await window.__hermodListen(event);
        }
        return () => handlers.get(event).delete(handler);
      },
    },
    window: {
      getCurrentWindow: () => ({ label }),
    },
  };
  window.__hermodEmit = (event, payload) => {
    for (const handler of handlers.get(event) ?? []) handler({ event, id: 0, payload });
  };
  // The app's CSP is served with the page. Violations from the app's scripts are errors;
  // Playwright's own injected styles (no source file) are not the app's.
  document.addEventListener('securitypolicyviolation', (event) => {
    if (!event.sourceFile) return;
    console.error(`CSP violation: ${event.effectiveDirective} ${event.blockedURI} at ${event.sourceFile}:${event.lineNumber}`);
  });
  // As Tauri does with `freezePrototype`.
  Object.freeze(Object.prototype);
}
