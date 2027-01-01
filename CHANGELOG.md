# Changelog

All notable changes to Hermod are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Versions follow
[Semantic Versioning](https://semver.org/) (`X.Y.Z`); a release is tagged `vX.Y.Z`.

## [Unreleased]

## [0.3.1] - 2027-01-01

### Security

- Updated ammonia to 4.2.9, which fixes a security problem ([RUSTSEC-2026-0756](https://rustsec.org/advisories/RUSTSEC-2026-0756.html))

## [0.3.0] - 2026-12-30

### Added

- Windows: Settings → General → Desktop integration adds Hermod to the Start menu and registers it for `mailto:` links, and removes both again; then it opens the Windows settings to make Hermod the default
- macOS and Linux: **Set as default** makes Hermod the app for `mailto:` links
- Markdown tables have borders, a header and aligned columns, in your own mail in the reader and in the HTML version sent; wide ones scroll
- Dragging over free time in the week view creates an event for that time
- Adding another account fills in **Your name** from the first one

### Changed

- The intro step for mail links does the work itself instead of listing instructions
- Linux: the app menu entry is now under Settings → General → Desktop integration; existing entries keep working
- The text view of HTML mails no longer draws borders around tables, which left empty boxes and stray lines from layout tables
- Encrypted mail also marks its subject in the older format, so Thunderbird can show it, and Hermod shows the encrypted subject of mail that has only that format

### Fixed

- Ctrl+A (⌘A) selects the messages in the list or the text of the open message, no longer the whole window
- The empty calendar shows the normal pointer instead of the one for copying
- Editing a mail account tests a changed login before anything is saved, like **Add account** does; **Save without checking** saves it anyway
- Invitation mail goes out at once even if the server fails on another calendar change
- A reply to one occurrence of a repeating event counts for that occurrence also if the two calendars write its time in different time zones
- Keeping your version of a contact after a failed move to another address book no longer overwrites what others changed in fields you did not edit
- A flag set on mail that arrived while its folder was being synced no longer disappears until the next sync
- Changes to a message moved into a folder that was never synced can no longer reach another message if the server renumbers that folder
- Removing a cancelled invitation no longer makes a calendar server such as Nextcloud send the organizer a decline
- Exported and saved mail no longer has the `Authentication-Results: import.hermod.invalid` line Hermod adds at import
- Choosing **Calendar server** for invitations warns when that server does not send any
- Linux: new events get the time zone set on the computer, not another one with the same rules (such as Arctic/Longyearbyen for Europe/Berlin)
- Attendees and recipients whose name only repeats their address are entered without a name
- Linux: **Remove old copy** no longer names the web view's data, which stays in the default folder, as files of others
- The intro keeps its height from step to step
- Windows: scrollbars are slim and stay inside the rounded corners of dialogs, menus and text fields

### Security

- Updated html2text, which makes the text view of HTML mails, to its security release 0.17.5

## [0.2.2] - 2026-12-28

### Fixed

- Linux: the window's title bar shows Hermod's icon instead of a generic one on KDE Plasma (Wayland) when Hermod is in the app menu

## [0.2.1] - 2026-12-28

### Fixed

- macOS: the whole app is signed ad hoc, so macOS should no longer call the download damaged; the first start still needs a confirmation

### Security

- Linux: another program can no longer cut Hermod off from D-Bus, which stopped notifications for example, with a malformed message ([RUSTSEC-2026-0724](https://rustsec.org/advisories/RUSTSEC-2026-0724.html))

## [0.2.0] - 2026-12-28

### Added

- **Clear spam** in the context menu of the Junk (or Spam) folder moves all its mail to Trash, with Undo
- **Add account** tests the login to the incoming and the sending server before anything is saved; if one fails, the form stays open and names the server, and **Add without checking** adds the account anyway
- The welcome page can start the intro tour again
- The week view points to events above and below the visible hours, and marks the hour that is skipped or repeated when the clocks change
- **All unread** above the accounts lists the unread mail of all accounts in one list, with the account and folder of each message. Switch it on in Settings → General, which also chooses the accounts and whether folders besides the inboxes take part. A message you read stays listed until you open another folder

### Changed

- New message and compose windows open on the monitor you are working on, over the current window, instead of on the primary screen
- The intro leads with **Add account**, and the welcome page mentions POP3 and says correctly where passwords go and when remote images load
- The hours of the week view and event reminders follow the regional format (12- or 24-hour clock)
- Switching a repeating event between **This event** and **All events** asks before it discards your changes
- Another accounts file (`HERMOD_CONFIG`, `--config`) has its own passwords, so a test setup no longer overwrites or uses your real ones; enter them once more there
- An event over several days is one bar over all of them in the week and the month, with its start and end time; the list says which day of the event it is
- The week view opens at the first event of the week if that is before 07:00, and always with the current time in view; it keeps its place when calendars sync or you go to another week
- Many events at the same time stay readable: the week shows as many side by side as fit and the rest behind "+N"; many all-day events and calendars fold up the same way
- Hermod opens with the view it was closed with (folder, All unread, calendar or contacts) and the message that was selected

### Fixed

- One message the server keeps putting off (a mistyped recipient domain, for example) no longer holds back all later mail
- One contact or event the server fails on no longer stops the account's sync; a change refused for lack of space is listed and can be discarded
- A contact or event edited while its account was syncing could be overwritten by the server's version without a word
- Marking or flagging a message right after it was moved or received, or while a sync ran, could be undone by the next sync
- Older versions of a draft stayed on the server if the Drafts folder had not been synced yet
- Editing a repeating event keeps its first day of the week and its last day, and answering one occurrence no longer moves it
- Attendees could miss an update or a cancellation after one occurrence of a series had been changed in another program
- Undoing one of two waiting moves shows the message in the right folder
- Deleting a message no longer breaks a waiting import of the same mail
- Faster sync after another program deleted many messages
- Hermod sometimes started with the second account's inbox instead of the first one's
- Text typed while a message was being sent could be lost when sending failed; the window now waits for the outcome and keeps the text
- Attachments still being read when you pressed Send were left out of the message
- Undo after flagging or marking several messages also changed those that already had the flag
- A shortcut such as R or S pressed while the next message was loading acted on the previous one
- Hermod connects quickly when the network's IPv6 (or IPv4) route is broken, instead of waiting for a timeout
- Gmail addresses found through DNS show the hint about app passwords, and a provider Hermod cannot sign in to no longer asks you to trust its servers
- Clearer messages when a server name cannot be found (on Windows, too), and "Removed" instead of "Account saved" after removing an account
- Mail dates and the calendar's today update after midnight
- A late answer to an earlier search no longer disturbs the current one
- Escape in an input method (Japanese or Chinese, for example) no longer closes the compose window or clears a search
- Space opens events in the calendar's list and week views, as Enter does
- Closing the event editor or the settings while something was loading could stop the app from responding
- A dialog opened right after another one was closed no longer closes by itself
- The week view's day names and all-day events line up with the days where a scroll bar takes space
- Short events and events in narrow windows always show their title; the time follows where there is room
- The keyboard focus stays on the same event when the calendar syncs
- Calendar colours that match the background (white, pale yellow, black, navy) are visible in the light and the dark theme, and cancelled events are readable
- Events without a title say so everywhere, and titles written from right to left are cut at the right end
- What an account downloads (Settings → Storage) still applies after a restart; before, Hermod went back to downloading everything, and the next change of the settings removed the choice from the accounts file

### Security

- Updated the library that cleans HTML mail (ammonia 4.2.7), which fixes a gap in its check of links, and the D-Bus library on Linux (zbus 6.9.0)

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

[Unreleased]: https://github.com/dfuchss/hermod/compare/v0.3.1...HEAD
[0.3.1]: https://github.com/dfuchss/hermod/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/dfuchss/hermod/compare/v0.2.2...v0.3.0
[0.2.2]: https://github.com/dfuchss/hermod/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/dfuchss/hermod/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/dfuchss/hermod/compare/v0.1.3...v0.2.0
[0.1.3]: https://github.com/dfuchss/hermod/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/dfuchss/hermod/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/dfuchss/hermod/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/dfuchss/hermod/releases/tag/v0.1.0
