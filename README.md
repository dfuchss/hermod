<p align="center">
  <img src="app/src-tauri/icons/icon.png" width="128" alt="Hermod logo">
</p>

<h1 align="center">Hermod</h1>

<p align="center"><em>A personal mail client: offline first, private, with OpenPGP and S/MIME.</em></p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/main-dark.png">
    <img src="docs/screenshots/main-light.png" alt="Hermod's main window: accounts and folders, the message list and a message with attachments" width="800">
  </picture>
</p>

Hermod is a mail client for macOS, Linux and Windows. It reads and sends mail over IMAP, POP3 and SMTP, syncs contacts and calendars over CardDAV and CalDAV, and signs and encrypts with OpenPGP and S/MIME through your own GnuPG. Every message is stored locally, so it is readable and searchable without a connection, and changes made offline are sent once the server is back. You write in Markdown.

It is written in Rust: a headless engine over SQLite with FTS5, a [Tauri v2](https://v2.tauri.app/) app with a [Leptos](https://leptos.dev/) UI, and a command-line client on the same engine.

## Features

- IMAP (with IDLE, QRESYNC and CONDSTORE) and POP3 accounts with SMTP, set up from the email address by autodiscovery.
- Offline first: local store, queued changes, an outbox, and Undo for moves, deletes and sending.
- Archive, Junk, folders, multi-select, keyboard shortcuts, and full-text search with filters.
- Markdown compose in its own window, drafts that save themselves, identities with named signatures; `Enter` never sends, and recipients are chips.
- Mail rules that sort new mail before it is announced; printing; import of `.eml` and mbox files, export of folders to mbox, export of a folder as a tree of `.eml` files and import of such a tree (e.g. a MailStore export) into a POP3 account, and settings export without passwords.
- Download options per account and folder (headers only, recent mail whole, a size limit), a storage view and Free space, and a search on the server.
- HTML mail sanitised and sandboxed; remote images blocked unless you allow them for a verified sender.
- Contacts and calendars over CardDAV and CalDAV, editable offline, plus a local address book; invitations (iMIP) sent for your own events and answered from the message, by Hermod or by the calendar server, set per calendar account.
- OpenPGP and S/MIME with pinned recipient keys, Autocrypt, protected headers, encrypted drafts, and DKIM/DMARC checks of received mail; create, import and back up your own OpenPGP key in the app.
- Everything is edited in the Settings screen; `accounts.toml` holds the same.
- Notifications, an unread badge, and `mailto:` links.
- No server of its own and no telemetry; passwords in the system keychain.

All features: [Features](docs/Features.md).

| Signed and encrypted mail | Compose |
|---|---|
| ![An encrypted message with its security chips](docs/screenshots/security-light.png) | ![The compose window with Markdown](docs/screenshots/compose-light.png) |
| **Calendar** | **Adding an account** |
| ![The calendar's week](docs/screenshots/calendar-light.png) | ![The add-account dialog with discovered settings](docs/screenshots/add-account-light.png) |
| **Mail rules** | **Storage** |
| ![The rule editor](docs/screenshots/rule-editor-light.png) | ![Settings → Storage](docs/screenshots/settings-storage-light.png) |

The screenshots show the demo mode with made-up people; each also exists in dark mode.

## Status

Hermod is a personal project in development. It is used on macOS and Windows; Linux has been tried on a KDE Plasma desktop. There are no prebuilt downloads yet; release builds update themselves from the GitHub Releases (About Hermod: check, install, switch automatic checks off) once there are any, see [Releasing](docs/Releasing.md). What is still missing, such as OAuth2 sign-in, is on [Known limitations](docs/Known-Limitations.md) and the [Roadmap](docs/Roadmap.md).

## Installation

Build it from source. You need Rust through rustup (the toolchain is pinned in `rust-toolchain.toml`), [Trunk](https://trunkrs.dev/), the Tauri CLI (`cargo install tauri-cli --version "^2"`) and, for encryption, GnuPG 2.4 or newer.

```sh
scripts/check.sh                                        # fmt, UI build, clippy (native and wasm), tests
(cd app/src-tauri && cargo tauri dev)                   # run with a live-reloading UI
(cd app/src-tauri && cargo tauri build --bundles app)   # → target/release/bundle/macos/Hermod.app
```

Details per platform: [Building](docs/Building.md), [macOS](docs/macOS.md), [Linux](docs/Linux.md), [Windows](docs/Windows.md). To try it without a real account, run the demo mode or the local test servers in Docker: [docs/try-it.md](docs/try-it.md).

## Privacy

Hermod talks to your mail and DAV servers, and otherwise only when needed: to find server settings when you add an account (your domain's autoconfig, DNS, and optionally Thunderbird's provider database), to check DKIM in DNS, to load remote images you allowed, to look up keys when you ask, and to fetch certificate revocation lists if you turn that on, and (release builds) to check GitHub for a newer version, which About Hermod can switch off. The local store in your user's data directory is not encrypted; encrypted mail stays encrypted in it, and its decrypted text is never written or indexed. Details: [Privacy and security](docs/Privacy-and-Security.md).

## Documentation

The documentation is in [`docs/`](docs/Home.md): [usage](docs/Usage.md), [contacts and calendar](docs/Contacts-and-Calendar.md), [encryption](docs/Encryption.md), the [settings reference](docs/Settings.md), [troubleshooting](docs/Troubleshooting.md), and for development the [architecture](docs/Architecture.md), the [checks](docs/Checks.md) and the [screenshots](docs/Screenshots.md).

## License

Hermod is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version. See [`LICENSE`](LICENSE).

Copyright © 2026 Dominik Fuchß
