# Hermod

*A personal mail client: offline first, private, with OpenPGP and S/MIME.*

Hermod is a mail client for macOS, Linux and Windows. It reads and sends mail over IMAP, POP3 and SMTP, syncs contacts and calendars over CardDAV and CalDAV, and signs and encrypts with OpenPGP and S/MIME through your own GnuPG. Every message is stored locally, so it is readable and searchable without a connection, and changes made offline are sent once the server is back. You write in Markdown.

It is written in Rust: a headless engine over SQLite with FTS5, a [Tauri v2](https://v2.tauri.app/) app with a [Leptos](https://leptos.dev/) UI, and a command-line client on the same engine. There is no server of its own and no telemetry.

![Hermod's main window with the message list and a message](screenshots/main-light.png)

## Using Hermod

- [Features](Features): what Hermod does, with screenshots.
- [Usage](Usage): accounts, reading, triage, folders, search, writing, shortcuts.
- [Contacts and calendar](Contacts-and-Calendar): CardDAV, CalDAV and invitations.
- [Encryption and signatures](Encryption): OpenPGP, S/MIME, Autocrypt, protected headers, DKIM and DMARC.
- [Settings](Settings): every setting and the accounts file.
- [Privacy and security](Privacy-and-Security): where data lives, what goes over the network, the security design and audit.
- [Known limitations](Known-Limitations): what does not work yet.
- [Troubleshooting](Troubleshooting): common problems.
- [Roadmap](Roadmap): what is planned.

## Platforms

Install, data locations and desktop integration per platform:

- [macOS](macOS): macOS 14 or later, Apple silicon and Intel.
- [Linux](Linux): AppImage and plain binary for x86_64 and aarch64.
- [Windows](Windows): Windows 10 and 11, x86_64, as a portable program.

## Development

- [Building](Building): building from source, the CLI and the demo mode.
- [Architecture](Architecture): the crates, the engine and the store.
- [Checks](Checks): `scripts/check.sh`, the Docker integration suites and the browser UI tests.
- [Screenshots](Screenshots): how the screenshots are taken.
- [Trying Hermod](try-it): the built app and the local test servers.
- [Manual test checklist](manual-test-checklist): click-through checks.
- [Releasing](Releasing): the release files and how Hermod updates itself.

The changes of every version are in the [changelog](https://github.com/<<REPO>>/blob/main/CHANGELOG.md).
