# Hermod

A personal, cross-platform mail client built with Rust and Tauri.

## Planned features

- Mail via IMAP, POP3 and SMTP
- Calendar and contacts via CalDAV and CardDAV (Nextcloud)
- OpenPGP through `gpg`, S/MIME afterwards
- Writing in plain text and Markdown

Hermod is at milestone M0: the workspace skeleton, a Tauri window and a Leptos UI showing the app version.

## Build

Needs Rust (the toolchain in `rust-toolchain.toml` is installed by rustup, including the wasm target), [Trunk](https://trunkrs.dev) and, for `cargo tauri`, the Tauri CLI (`cargo install tauri-cli --version "^2"`).

```sh
scripts/check.sh                      # fmt, UI build, clippy (native + wasm), tests
cd app/src-tauri && cargo tauri dev   # run with live reload
cd app/src-tauri && cargo tauri build # bundle
```

## License

GPL-3.0-or-later
