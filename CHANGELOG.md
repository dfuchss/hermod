# Changelog

All notable changes to Hermod are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Versions follow
[Semantic Versioning](https://semver.org/) (`X.Y.Z`); a release is tagged `vX.Y.Z`.

## [Unreleased]

### Added

- **Clear spam** in the context menu of the Junk (or Spam) folder moves all its mail to Trash, with Undo
- The week view points to events above and below the visible hours, and marks the hour that is skipped or repeated when the clocks change

### Changed

- An event over several days is one bar over all of them in the week and the month, with its start and end time; the list says which day of the event it is
- The week view opens at the first event of the week if that is before 07:00, and always with the current time in view; it keeps its place when calendars sync or you go to another week
- Many events at the same time stay readable: the week shows as many side by side as fit and the rest behind "+N"; many all-day events and calendars fold up the same way

### Fixed

- The week view's day names and all-day events line up with the days where a scroll bar takes space
- Short events and events in narrow windows always show their title; the time follows where there is room
- The keyboard focus stays on the same event when the calendar syncs
- Calendar colours that match the background (white, pale yellow, black, navy) are visible in the light and the dark theme, and cancelled events are readable
- The hours beside the week follow the regional time format, events without a title say so everywhere, and titles written from right to left are cut at the right end

## [0.1.3] - 2026-12-22

### Added

- **View source** in the reader's toolbar shows the stored message as text, to read or copy

### Changed

- macOS asks for Keychain access once for Hermod instead of once per account: all passwords now live in one keychain entry, and existing ones move there on first use
- Plain text mail is easier to read: separator lines (`──────`, `=====`) show as a thin rule and runs of empty lines as one
- The Text/HTML switch and the pin sit at the end of the divider line instead of taking a row of their own

## [0.1.2] - 2026-12-20

### Fixed

- The event editor's date and time fields follow the regional format (24-hour time and day-first dates for an English system set to Germany) instead of the system language; a date field has a calendar to pick from

## [0.1.1] - 2026-12-20

### Added

- Drag messages onto a folder of the same account in the sidebar to move them there (with Undo)

### Fixed

- Events you organize can be edited when only a calendar account knows your address (no mail account for it, or a login that differs from your calendar address); the server tells the attendees where it schedules
- Answering an invitation needs no mail account when the calendar server sends the answer

## [0.1.0] - 2026-12-19

First release, a beta: Hermod is used every day by its author, but expect rough edges.

### Added

**Mail**

- IMAP and POP3 accounts with SMTP for sending, several accounts side by side
- Server autodiscovery from the email address: the domain's autoconfig file, DNS SRV records, Thunderbird's provider database, then a probe of the usual host names and mail exchangers
- Offline first: every message is stored locally; moves, deletes and sent mail made offline wait in a queue and outbox until the server is back
- IMAP IDLE on the INBOX, QRESYNC and CONDSTORE where the server has them; POP3 into local folders with leave-on-server options
- Archive, Junk, flag, move, delete, multi-select and bulk actions, with Undo before a change reaches the server
- A classic message list with sorting and quick filters; folders created, renamed and deleted also offline
- Full-text search over all stored mail with filters (`from:`, `subject:`, `has:attachment`, `is:unread`, `after:` and more), and a search on the server
- Mail rules on new INBOX mail and on demand
- Download options per account and folder (headers only, recent or small mail whole), a storage view and Free space; large mail is downloaded only by hand
- Import of `.eml` and mbox files and of `.eml` folder trees (such as MailStore Home or Thunderbird exports) into a POP3 account; export of folders as mbox or `.eml` trees, of single messages and of the settings without passwords
- Messages in windows of their own, printing, keyboard shortcuts (`?` lists them) and context menus
- Desktop notifications, the unread count on the Dock or taskbar icon, and Hermod as the default `mailto:` app

**Writing**

- Markdown in a separate compose window, optionally also sent as HTML
- Undo send, an outbox, several identities per account and named plain-text signatures
- Recipient chips with completion from address books and stored mail

**Reading and privacy**

- Sanitised HTML in a sandbox, text by default and HTML per sender; remote images blocked unless allowed for a verified sender; links open after confirming the address
- No server of its own and no telemetry; passwords in the system keychain

**Encryption**

- OpenPGP (PGP/MIME) and S/MIME through your own GnuPG 2.4 or newer: sign, encrypt, verify, decrypt
- OpenPGP key setup when an account is added (create, import or reuse a key), key backup and an expiry warning; S/MIME `.p12` import
- Pinned recipient keys, Autocrypt, protected headers and encrypted drafts
- DKIM and DMARC checks of received mail, shown next to the sender

**Contacts and calendar**

- CardDAV address books and CalDAV calendars, editable offline, plus a Local address book
- Week, month and list views of the calendar
- Invitations in mail (iMIP) answered from the message; per calendar account, Hermod or the server sends invitations and replies

**Platforms**

- macOS 14+ (Apple silicon and Intel; ad-hoc signed), Linux (x86_64 and aarch64; AppImage or plain binary) and Windows 10/11 (portable executable)
- Release builds update themselves from GitHub Releases, checked against `SHA256SUMS`; the automatic check can be switched off
- Light and dark theme; every option in the Settings screen

[Unreleased]: https://github.com/dfuchss/hermod/compare/v0.1.3...HEAD
[0.1.3]: https://github.com/dfuchss/hermod/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/dfuchss/hermod/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/dfuchss/hermod/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/dfuchss/hermod/releases/tag/v0.1.0
