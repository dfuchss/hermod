# Building from source

Hermod needs:

- [Rust](https://rustup.rs/) through rustup: `rust-toolchain.toml` pins the toolchain (currently 1.100.1) with the `wasm32-unknown-unknown` target, and rustup installs it on the first build.
- [Trunk](https://trunkrs.dev/) for the UI (`cargo install trunk --locked`, or `brew install trunk`).
- The [Tauri CLI](https://v2.tauri.app/reference/cli/) for bundles and the live-reloading dev mode: `cargo install tauri-cli --version "^2" --locked`.
- [GnuPG](https://gnupg.org/) 2.4 or newer at run time, for OpenPGP and S/MIME (`brew install gnupg` on macOS).

```sh
git clone https://github.com/dfuchss/hermod.git
cd hermod
scripts/check.sh                          # formatting, UI build, clippy, tests
(cd app/src-tauri && cargo tauri dev)     # run with a live-reloading UI
```

## macOS

Hermod needs macOS 14 or later.

```sh
(cd app/src-tauri && cargo tauri build --bundles app)   # → target/release/bundle/macos/Hermod.app
```

The bundle is ad-hoc signed only (release assets are re-signed and zipped as [Releasing](Releasing) describes). Copy it to `/Applications`; if Gatekeeper refuses a copy that was downloaded or sent over AirDrop, right-click it and choose Open. [Trying Hermod](try-it) keeps a copy in `target/dist/` and explains how to run it against local test servers.

## Linux and Windows

Hermod is written for macOS, Linux and Windows, and the CI workflow runs `scripts/check.sh` on all three (it is currently disabled). Hermod is used on macOS and Windows and has been tried on Linux with KDE Plasma; see [Linux](Linux) and [Windows](Windows).

On Linux, Tauri needs the WebKitGTK development packages:

```sh
# Debian/Ubuntu
sudo apt-get install -y libwebkit2gtk-4.1-dev libgtk-3-dev libsoup-3.0-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev
```

`tauri.conf.json` lists the macOS `app` bundle and `tauri.linux.conf.json` the AppImage, which it names after the package (`hermod_<version>_<arch>.AppImage`, as the release workflow expects); on Windows build the binary with `cargo tauri build --no-bundle`. Other formats can be named with `--bundles` (for example `deb`, `rpm`, `nsis`).

## The command-line client

`hermod-cli` drives the same engine without the app, for trying and debugging it:

```sh
cargo run -p hermod-cli -- --help
cargo run -p hermod-cli -- account add work --host imap.example.org --username ada@example.org
cargo run -p hermod-cli -- sync
cargo run -p hermod-cli -- search invoice
```

It uses the same accounts file, data directory, keychain and GnuPG home as the app (another accounts file has [its own passwords](Settings)); `--config`, `--data-dir` and `--gnupg-home` (or `HERMOD_CONFIG`, `HERMOD_DATA_DIR` and `HERMOD_GNUPG_HOME`) choose others. For the data directory, `--data-dir` (or `HERMOD_DATA_DIR`) comes first, then a folder chosen in the app's Settings → Storage (named in `storage.toml` next to the accounts file), then the platform's folder; see [Settings](Settings#where-the-mail-data-is). Quit the app first: one data directory is used by one process at a time.

## Demo mode

The `demo` feature runs the app with fictional accounts on in-memory fake servers, a throwaway data directory and a mock keychain; nothing real is read or written, and sending "succeeds" without leaving the process. A demo build refuses to start without `HERMOD_DEMO=1`, and release builds cannot contain it.

```sh
cargo build -p hermod --features demo
(cd app/ui && trunk serve)                # in a second terminal
HERMOD_DEMO=1 target/debug/hermod
```

`HERMOD_DEMO_VIEW` opens a given screen (for example `reader`, `compose`, `discover`, `encrypted`, `calendar`, `invitation`, `settings`), `HERMOD_DEMO_THEME=dark` the dark theme. The full list is in the [manual test checklist](manual-test-checklist#setup) and in `app/src-tauri/src/demo.rs`. Signed and encrypted demo mail needs `gpg` (and `gpgsm` for S/MIME) on `PATH`.

## Local test servers

`scripts/dev-servers.sh` runs Dovecot, Postfix, Nextcloud and Radicale in Docker with fictional, seeded accounts, and `scripts/dev-app.sh` starts a debug Hermod against them in its own directories. See [Trying Hermod](try-it#against-the-docker-test-servers).

## Keeping `target/` small

The dev profile keeps only line tables for Hermod's own crates and no debug info for dependencies, and incremental builds are off; a full build still takes about 16 GB. `CARGO_TARGET_DIR` lets several checkouts share one folder.
