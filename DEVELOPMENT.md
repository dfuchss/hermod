# Development

How to build and check Hermod quickly. The details are in the wiki: [Building](https://github.com/dfuchss/hermod/wiki/Building) (macOS, Linux, Windows, the command-line client, the demo mode), [Architecture](https://github.com/dfuchss/hermod/wiki/Architecture), [Checks](https://github.com/dfuchss/hermod/wiki/Checks), [Trying Hermod](https://github.com/dfuchss/hermod/wiki/try-it) (local test servers), the [manual test checklist](https://github.com/dfuchss/hermod/wiki/manual-test-checklist), [Screenshots](https://github.com/dfuchss/hermod/wiki/Screenshots) and [Releasing](https://github.com/dfuchss/hermod/wiki/Releasing).

## Requirements

- [Rustup](https://rustup.rs/); the toolchain (with the `wasm32-unknown-unknown` target) is pinned in `rust-toolchain.toml` and installed on first use.
- [Trunk](https://trunkrs.dev/) and the [Tauri CLI](https://v2.tauri.app/reference/cli/) 2.
- On Linux the WebKitGTK and GTK development packages, on Windows the Microsoft C++ Build Tools: see [Building](https://github.com/dfuchss/hermod/wiki/Building).
- [GnuPG](https://gnupg.org/) 2.4 or newer (with `gpgsm`) for the encryption tests and for OpenPGP and S/MIME at run time.

```sh
rustup toolchain install                 # reads rust-toolchain.toml
cargo install trunk --locked
cargo install tauri-cli --version "^2" --locked
```

## Build and run

```sh
cd app/src-tauri
cargo tauri dev                          # run with a live-reloading UI
cargo tauri build --bundles app          # macOS: Hermod.app
cargo tauri build --no-bundle            # Linux and Windows: the plain binary in target/release
cargo tauri build --bundles deb,rpm,appimage   # Linux packages
```

The demo mode with fictional accounts on in-memory fake servers needs no mail account; see [Building](https://github.com/dfuchss/hermod/wiki/Building#demo-mode).

## Check

```sh
scripts/check.sh                         # formatting, UI build, clippy, tests
```

`scripts/check.sh` must pass before every commit. The Docker integration suites and the browser UI tests are described in [Checks](https://github.com/dfuchss/hermod/wiki/Checks). User-visible changes get an entry under `## [Unreleased]` in [`CHANGELOG.md`](CHANGELOG.md), in the format described in [Releasing](https://github.com/dfuchss/hermod/wiki/Releasing#changelog).

The wiki pages live in [`docs/`](docs) and are mirrored into the wiki on every push to `main`; edit them there.
