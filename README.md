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

## Why Hermod

I wanted one client for mail, calendar and contacts that fits the way I work and is fast, even with tens of thousands of messages. None of the existing ones did both, so I built Hermod. It is a personal project: it does what I need every day, and it may well suit you too.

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

The full list is on [Features](https://github.com/dfuchss/hermod/wiki/Features).

| Signed and encrypted mail | Writing with Markdown |
|---|---|
| ![An encrypted message with its security badges](docs/screenshots/security-light.png) | ![The compose window with Markdown](docs/screenshots/compose-light.png) |
| **Your calendar** | **Adding an account** |
| ![The calendar's week](docs/screenshots/calendar-light.png) | ![The add-account dialog with discovered settings](docs/screenshots/add-account-light.png) |
| **Mail rules** | **What is stored offline** |
| ![The rule editor](docs/screenshots/rule-editor-light.png) | ![Settings → Storage](docs/screenshots/settings-storage-light.png) |

The screenshots show the demo mode with made-up people. Each one also exists in dark mode.

## Installation

Download the file for your machine from the [latest release](https://github.com/dfuchss/hermod/releases/latest); `SHA256SUMS` lists the checksums. The builds are not signed with a vendor certificate, so the first start needs one confirmation.

| Platform | File | Install and first start |
|---|---|---|
| macOS 14+, Apple silicon | `hermod-macos-arm64.zip` | [macOS](https://github.com/dfuchss/hermod/wiki/macOS) |
| macOS 14+, Intel | `hermod-macos-x86_64.zip` | [macOS](https://github.com/dfuchss/hermod/wiki/macOS) |
| Linux, x86_64 | `hermod-linux-x86_64.AppImage` (bundles its libraries) or `hermod-linux-x86_64` (uses the system's WebKitGTK 4.1) | [Linux](https://github.com/dfuchss/hermod/wiki/Linux) |
| Linux, aarch64 | `hermod-linux-aarch64.AppImage` or `hermod-linux-aarch64` | [Linux](https://github.com/dfuchss/hermod/wiki/Linux) |
| Windows 10 and 11, x86_64 | `hermod-windows-x86_64.exe` (portable, no installer) | [Windows](https://github.com/dfuchss/hermod/wiki/Windows) |

The macOS app is ad-hoc signed but not notarized: allow it once under System Settings → Privacy & Security → **Open Anyway** (on older macOS, right-click it and choose **Open**). Windows SmartScreen asks once too: **More info**, then **Run anyway**. For OpenPGP and S/MIME, install GnuPG 2.4 or newer.

You only download Hermod once: it checks GitHub for new versions, shows a dot on the Help button when one is out, and installs it from **About Hermod**, where you can also turn the automatic check off. This works when it runs from the downloaded file in a folder you may write to, on macOS from `/Applications` or `~/Applications`. The changes of every version are in the [changelog](CHANGELOG.md).

Hermod is a personal project. Its author uses it every day on macOS and Windows, and it has been tried on Linux with KDE Plasma. Not there yet: sign-in with OAuth2 (needed for Gmail and Microsoft 365 when app passwords are off), Exchange, and a few other things listed on [Known limitations](https://github.com/dfuchss/hermod/wiki/Known-Limitations) and the [Roadmap](https://github.com/dfuchss/hermod/wiki/Roadmap).

## Your privacy

Hermod connects only to your own mail and calendar servers, and otherwise only when there is a reason:
- to find server settings when you add an account;
- to check DKIM in DNS;
- to load remote images you allowed;
- to look up keys when you ask;
- to check certificate revocation, if you turn that on;
- to look for a new version, which you can switch off.

Your mail is stored in your user's data folder. The store itself is not encrypted, but encrypted mail stays encrypted in it, and its decrypted text is never written to disk or indexed. Details: [Privacy and security](https://github.com/dfuchss/hermod/wiki/Privacy-and-Security).

## Documentation

The [wiki](https://github.com/dfuchss/hermod/wiki) has [using Hermod](https://github.com/dfuchss/hermod/wiki/Usage), [contacts and calendar](https://github.com/dfuchss/hermod/wiki/Contacts-and-Calendar), [encryption and signatures](https://github.com/dfuchss/hermod/wiki/Encryption), [all settings](https://github.com/dfuchss/hermod/wiki/Settings), [privacy and security](https://github.com/dfuchss/hermod/wiki/Privacy-and-Security), the [known limitations](https://github.com/dfuchss/hermod/wiki/Known-Limitations), [troubleshooting](https://github.com/dfuchss/hermod/wiki/Troubleshooting) and, per platform ([macOS](https://github.com/dfuchss/hermod/wiki/macOS), [Windows](https://github.com/dfuchss/hermod/wiki/Windows), [Linux](https://github.com/dfuchss/hermod/wiki/Linux)), the install steps and data locations.

## Building from source

Hermod is written in Rust. A headless engine stores mail in SQLite with full-text search, and both the desktop app ([Tauri v2](https://v2.tauri.app/) with a [Leptos](https://leptos.dev/) UI) and a command-line client run on that engine. To build it yourself or to contribute, see [DEVELOPMENT.md](DEVELOPMENT.md) and [Building](https://github.com/dfuchss/hermod/wiki/Building).

## License

Hermod is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version. See [`LICENSE`](LICENSE).

Copyright © 2026 Dominik Fuchß
