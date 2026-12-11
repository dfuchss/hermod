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
- Markdown compose in its own window, drafts that save themselves, identities with signatures.
- HTML mail sanitised and sandboxed; remote images blocked unless you allow them for a verified sender.
- Contacts and calendars over CardDAV and CalDAV, editable offline; invitations (iMIP) answered from the message.
- OpenPGP and S/MIME with pinned recipient keys, Autocrypt, protected headers, encrypted drafts, and DKIM/DMARC checks of received mail.
- Notifications, an unread badge, and `mailto:` links.
- No server of its own and no telemetry; passwords in the system keychain.

All features: [Features](https://github.com/dfuchss/hermod/wiki/Features).

| Signed and encrypted mail | Compose |
|---|---|
| ![An encrypted message with its security chips](docs/screenshots/security-light.png) | ![The compose window with Markdown](docs/screenshots/compose-light.png) |
| **Calendar** | **Adding an account** |
| ![The calendar's week](docs/screenshots/calendar-light.png) | ![The add-account dialog with discovered settings](docs/screenshots/add-account-light.png) |

The screenshots show the demo mode with made-up people; each also exists in dark mode.

## Status

Hermod is a personal project in development. It is used on macOS; Linux and Windows are meant to work but have not been tried. There are no prebuilt downloads. What is still missing, such as OAuth2 sign-in or creating keys in the app, is on [Known limitations](https://github.com/dfuchss/hermod/wiki/Known-Limitations) and the [Roadmap](https://github.com/dfuchss/hermod/wiki/Roadmap).

## Installation

Build it from source. You need Rust through rustup (the toolchain is pinned in `rust-toolchain.toml`), [Trunk](https://trunkrs.dev/), the Tauri CLI (`cargo install tauri-cli --version "^2"`) and, for encryption, GnuPG 2.4 or newer.

```sh
scripts/check.sh                                        # fmt, UI build, clippy (native and wasm), tests
(cd app/src-tauri && cargo tauri dev)                   # run with a live-reloading UI
(cd app/src-tauri && cargo tauri build --bundles app)   # → target/release/bundle/macos/Hermod.app
```

Details per platform: [Building](https://github.com/dfuchss/hermod/wiki/Building), [macOS](https://github.com/dfuchss/hermod/wiki/macOS), [Linux](https://github.com/dfuchss/hermod/wiki/Linux), [Windows](https://github.com/dfuchss/hermod/wiki/Windows). To try it without a real account, run the demo mode or the local test servers in Docker: [docs/try-it.md](docs/try-it.md).

## Privacy

Hermod talks to your mail and DAV servers, and otherwise only when needed: to find server settings when you add an account (your domain's autoconfig, DNS, and optionally Thunderbird's provider database), to check DKIM in DNS, to load remote images you allowed, to look up keys when you ask, and to fetch certificate revocation lists if you turn that on. The local store in your user's data directory is not encrypted; encrypted mail stays encrypted in it, and its decrypted text is never written or indexed. Details: [Privacy and security](https://github.com/dfuchss/hermod/wiki/Privacy-and-Security).

## Documentation

The documentation is in [`docs/`](docs/Home.md), mirrored to the [wiki](https://github.com/dfuchss/hermod/wiki): [usage](https://github.com/dfuchss/hermod/wiki/Usage), [contacts and calendar](https://github.com/dfuchss/hermod/wiki/Contacts-and-Calendar), [encryption](https://github.com/dfuchss/hermod/wiki/Encryption), the [settings reference](https://github.com/dfuchss/hermod/wiki/Settings), [troubleshooting](https://github.com/dfuchss/hermod/wiki/Troubleshooting), and for development the [architecture](https://github.com/dfuchss/hermod/wiki/Architecture), the [checks](https://github.com/dfuchss/hermod/wiki/Checks) and the [screenshots](https://github.com/dfuchss/hermod/wiki/Screenshots).

## License

Hermod is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version. See [`LICENSE`](LICENSE).

Copyright © 2026 Dominik Fuchß
