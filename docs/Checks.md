# Checks

```sh
scripts/check.sh                 # fmt, the release guards, UI build, clippy (native, UI bridge, wasm), tests
scripts/integration.sh [suite…]  # real servers in Docker
scripts/ui-test.sh [args…]       # click-through tests of the UI in a browser
```

## `scripts/check.sh`

Every commit must pass it. It runs:

1. `cargo fmt --check`.
2. **Release guards:** the dependency trees of the app and the CLI must not contain the test-only TLS roots (`test-roots`), the planted DNS answers (`test-dns`), `hermod-testkit`, or the `demo` and `ui-bridge` features.
3. `trunk build` of the UI (the app embeds it).
4. Clippy with warnings as errors: the workspace, the app with the UI test bridge, and the UI for wasm.
5. `cargo test --workspace`: unit tests and tests against in-process fake IMAP, POP3, SMTP and DAV servers, the store's frozen-schema and query-plan tests, and GnuPG tests in throwaway homes (these need `gpg` and `gpgsm` 2.4 or newer).

The lint rules are in the `[workspace.lints]` section of `Cargo.toml` (clippy pedantic, `unsafe_code` forbidden, `unwrap_used`, `print_stdout` and others denied, each allowed exception with its reason), the thresholds for function length, complexity and arguments in `clippy.toml`. The demo backend's own tests run with `cargo test -p hermod --features demo`.

The GitHub workflow `.github/workflows/check.yml` calls the shared Tauri workflows of [dfuchss/actions](https://github.com/dfuchss/actions): `scripts/check.sh` on macOS, Linux and Windows (Rust from `rust-toolchain.toml`, Trunk 0.22.2) and debug builds of the app with Tauri CLI 2.13.0; it is currently disabled. `.github/workflows/docs.yml` mirrors `docs/` into the wiki, see [Releasing](Releasing#wiki).

## Integration tests in Docker

`scripts/integration.sh` runs the tests of `crates/testkit` against real servers in Docker containers (testcontainers): Dovecot 2.4 and Postfix (docker-mailserver), Nextcloud and Radicale, with certificates from a throwaway certificate authority and fictional accounts. Suites: `imap`, `mutations`, `smtp`, `pop3`, `dav`, `contacts_edit`, `calendar_edit`, `imip`, `crypto`, `discovery`; without arguments it runs all of them. It is not part of `check.sh`: it needs Docker and pulls about 900 MB of images the first time.

On a Mac, [colima](https://github.com/abiosoft/colima) works: `colima start --cpu 3 --memory 3 --disk 20 --vm-type vz`; the script finds its socket. Containers and their volumes are removed after each suite.

Tests against your own server are opt-in: `cargo test --features it -- --ignored` with `HERMOD_IT_IMAP_HOST`, `HERMOD_IT_IMAP_USER` and `HERMOD_IT_IMAP_PASSWORD` (and the `HERMOD_IT_SMTP_*` variables for sending).

## UI tests in a browser

`scripts/ui-test.sh` builds the UI with Trunk and the demo app with the test-only `ui-bridge` feature (copied to `target/ui-bridge/hermod`), installs the Playwright packages and WebKit if needed, then runs `app/ui-tests/tests` in headless WebKit. Arguments go to `playwright test` (a file name, or `-g compose`). It needs Node.js.

The browser shows the real UI; a fake `window.__TAURI__` forwards every command and event over stdin and stdout to the demo app, whose real command handlers, permissions and demo state answer. The app's windows stay hidden, and the bridge needs no network socket. Each test gets its own throwaway home, config, data and GnuPG directories. The flows cover accounts, reading and triage, compose and drafts, folders and search, settings and security, contacts, calendar and conflicts, and an accessibility check with axe in both themes.

Screenshots of every step (light and dark), traces and the report land in `app/ui-tests/output/`. The [documentation screenshots](Screenshots) use the same harness with their own configuration.

## Manual tests

What automated tests cannot prove (the real web view, the keychain, pinentry, other mail clients, real DNS) is in the [manual test checklist](manual-test-checklist), run against the demo or the [local test servers](try-it#against-the-docker-test-servers).
