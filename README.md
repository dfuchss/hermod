# Hermod

A personal, cross-platform mail client built with Rust and Tauri.

## Planned features

- Mail via IMAP, POP3 and SMTP
- Calendar and contacts via CalDAV and CardDAV (Nextcloud)
- OpenPGP through `gpg`, S/MIME afterwards
- Writing in plain text and Markdown

Hermod is at milestone M0: the workspace skeleton, a Tauri window and a Leptos UI showing the app version.

## Notifications and the unread badge

Hermod shows a desktop notification (sender and subject only, never body text) for new mail in an INBOX, from IDLE, a sync or a POP3 poll. More than three new messages within a few seconds become one "N new messages". The first sync of an account, mail you already read, older mail moved into an INBOX and Hermod's own sent mail and drafts are never announced. Clicking a notification activates Hermod; it does not open the message. The dock icon (macOS) or launcher (Linux desktops with a badge API) shows the unread count of all INBOXes, Windows a red dot on the taskbar icon.

Turn the notifications off in the accounts file (`accounts.toml` in the Hermod configuration directory):

```toml
[notifications]
enabled = false
```

## Opening `mailto:` links

Hermod handles `mailto:` links (RFC 6068: to, cc, bcc, subject, body, in-reply-to; attachments, `from` and other headers are ignored) by opening a prefilled compose window; a second launch hands its link to the running instance. No program may set the default mail app for the user, so you choose it once:

- macOS: Apple Mail → Settings → Default email reader → Hermod (needs the bundled app, `cargo tauri build`).
- Windows: Settings → Apps → Default apps → Hermod (the installer registers the `mailto` scheme).
- Linux: `xdg-mime default <Hermod's .desktop file> x-scheme-handler/mailto`.

## Build

Needs Rust (the toolchain in `rust-toolchain.toml` is installed by rustup, including the wasm target), [Trunk](https://trunkrs.dev) and, for `cargo tauri`, the Tauri CLI (`cargo install tauri-cli --version "^2"`).

```sh
scripts/check.sh                      # fmt, UI build, clippy (native + wasm), tests
cd app/src-tauri && cargo tauri dev   # run with live reload
cd app/src-tauri && cargo tauri build # bundle
```

## License

GPL-3.0-or-later
