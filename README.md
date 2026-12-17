<p align="center">
  <img src="app/src-tauri/icons/icon.png" width="128" alt="Hermod logo">
</p>

<h1 align="center">Hermod</h1>

<p align="center"><em>Your mail, calendar and contacts in one calm app. It works offline, keeps your data private and encrypts mail when you need it.</em></p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/main-dark.png">
    <img src="docs/screenshots/main-light.png" alt="Hermod's main window: accounts and folders, the message list and a message with attachments" width="800">
  </picture>
</p>

Hermod is a mail client for macOS, Windows and Linux. It works with the mail accounts you already have (IMAP or POP3), and with your calendars and address books (CalDAV and CardDAV, such as Nextcloud, iCloud, Fastmail or Google). Every message is kept on your computer, so you can read, search and answer mail on a train without a connection. Hermod sends your changes once you are back online.

## What you get

**Mail that is always there**
- Add an account with just your email address; Hermod finds the server settings itself.
- Read, search and sort all your mail offline. Moves, deletes and replies wait in an outbox until there is a connection.
- Undo for moving, deleting and even sending.
- Full-text search with filters, and a search on the server when you need older mail.
- Open messages in their own windows, and use keyboard shortcuts and right-click menus for everything.
- You choose per account and folder how much is downloaded: only headers, recent mail whole, or everything up to a size limit.

**Writing**
- Write in Markdown in a separate compose window. Hermod sends it as normal formatted mail.
- Drafts save themselves. Pressing `Enter` never sends by accident.
- Recipients complete from your address books and appear as chips. Pick identities and named signatures.

**Staying organised**
- Archive, Junk, folders, multi-select and Mark all as read.
- Mail rules sort new mail before you are notified about it.
- Import `.eml` and mbox files. Export folders as mbox or as a folder tree of `.eml` files. Move a whole MailStore archive into a POP3 account; mails you already have are skipped.

**Calendar and contacts**
- A week view of your calendars and contact cards for your address books, synced with your server and editable offline.
- A Local address book for contacts that live only on your computer.
- Invite people to your events, and accept, tentatively accept or decline invitations right from the message. For each calendar account you choose whether Hermod or your calendar server sends the invitations and replies.

**Private and secure**
- No Hermod server, no account with us, and no telemetry. Passwords are kept in your system's keychain.
- Remote images are blocked unless you allow them for a sender you trust. HTML mail is cleaned and isolated.
- Sign and encrypt with OpenPGP or S/MIME, using your own GnuPG. Hermod can create, import and back up your OpenPGP key for you. Drafts of encrypted mail stay encrypted.
- Hermod checks whether received mail really comes from the sender's domain (DKIM and DMARC) and shows you the result.

**Fits your desktop**
- Notifications, an unread badge, `mailto:` links and printing.
- Light and dark theme. Every option is in the Settings screen, with no config files needed.

The full list is on [Features](docs/Features.md).

| Signed and encrypted mail | Writing with Markdown |
|---|---|
| ![An encrypted message with its security badges](docs/screenshots/security-light.png) | ![The compose window with Markdown](docs/screenshots/compose-light.png) |
| **Your calendar** | **Adding an account** |
| ![The calendar's week](docs/screenshots/calendar-light.png) | ![The add-account dialog with discovered settings](docs/screenshots/add-account-light.png) |
| **Mail rules** | **What is stored offline** |
| ![The rule editor](docs/screenshots/rule-editor-light.png) | ![Settings → Storage](docs/screenshots/settings-storage-light.png) |

The screenshots show the demo mode with made-up people. Each one also exists in dark mode.

## Getting Hermod

Hermod is a personal project and still in development. Its author uses it every day on macOS and Windows, and it has been tried on Linux with KDE Plasma.

**Download** Hermod for macOS, Windows or Linux from the [Releases page](https://github.com/dfuchss/hermod/releases). Open the app and add your first account with your email address. You only download it once: Hermod checks GitHub for new versions, shows a dot on the Help button when one is out, and installs it from **About Hermod**, where you can also turn the automatic check off.

The first release is still being prepared. Until it is published, Hermod has to be built from source; see [For developers](#for-developers).

Not there yet: sign-in with OAuth2 (needed for Gmail and Microsoft 365 when app passwords are off) and a few other things, listed on [Known limitations](docs/Known-Limitations.md) and the [Roadmap](docs/Roadmap.md).

## Your privacy

Hermod connects only to your own mail and calendar servers, and otherwise only when there is a reason:
- to find server settings when you add an account;
- to check DKIM in DNS;
- to load remote images you allowed;
- to look up keys when you ask;
- to check certificate revocation, if you turn that on;
- to look for a new version, which you can switch off.

Your mail is stored in your user's data folder. The store itself is not encrypted, but encrypted mail stays encrypted in it, and its decrypted text is never written to disk or indexed. Details: [Privacy and security](docs/Privacy-and-Security.md).

## Help

- [Using Hermod](docs/Usage.md)
- [Contacts and calendar](docs/Contacts-and-Calendar.md)
- [Encryption](docs/Encryption.md)
- [All settings](docs/Settings.md)
- [Troubleshooting](docs/Troubleshooting.md)
- Platform notes: [macOS](docs/macOS.md), [Windows](docs/Windows.md), [Linux](docs/Linux.md)

## For developers

Hermod is written in Rust. A headless engine stores mail in SQLite with full-text search, and both the desktop app ([Tauri v2](https://v2.tauri.app/) with a [Leptos](https://leptos.dev/) UI) and a command-line client run on that engine.

You need:
- Rust through rustup (the version is pinned in `rust-toolchain.toml`);
- [Trunk](https://trunkrs.dev/);
- the Tauri CLI (`cargo install tauri-cli --version "^2"`);
- for encryption, GnuPG 2.4 or newer.

```sh
scripts/check.sh                                        # formatting, lints and tests
(cd app/src-tauri && cargo tauri dev)                   # run with a live-reloading UI
(cd app/src-tauri && cargo tauri build --bundles app)   # build the macOS app
```

To build the Linux AppImage, run `cargo tauri build --bundles appimage` in `app/src-tauri`.

More for developers:
- [Building](docs/Building.md)
- [Architecture](docs/Architecture.md)
- [Checks](docs/Checks.md)
- [Trying Hermod](docs/try-it.md) (demo mode and local test servers)
- [Screenshots](docs/Screenshots.md)
- [Releasing](docs/Releasing.md)

## License

Hermod is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version. See [`LICENSE`](LICENSE).

Copyright © 2026 Dominik Fuchß
