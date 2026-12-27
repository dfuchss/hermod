# Features

- **Mail.** IMAP and POP3 accounts with SMTP for sending, several accounts side by side.
  - [Server autodiscovery](Usage#adding-an-account) from the email address: the domain's own autoconfig file, DNS SRV records, Thunderbird's provider database, then a probe of the usual host names and of the domain's mail exchangers.
  - Offline first: every message is stored locally and readable without a connection; changes made offline are queued and sent when the server is back.
  - IMAP IDLE on the INBOX, QRESYNC and CONDSTORE where the server has them; POP3 mail is downloaded into local folders, with leave-on-server options.
  - Archive, Junk, flag, move, delete, multi-select and bulk actions, with Undo for a few seconds before a change reaches the server.
  - [A classic message list](Usage#reading-mail): unread, flag, From (To in Sent and Drafts), subject, attachment, answered and date columns; sort by sender, subject or date, filter to unread, flagged or with attachments.
  - [All unread](Usage#all-unread), if you switch it on: the unread mail of all accounts in one list, with the account and folder of each message.
  - Hermod [opens with the view it was closed with](Usage#where-hermod-opens), with the same message selected.
  - Folders: create, rename and delete (with the folders inside), also offline; drag messages onto a folder.
  - [Mail rules](Usage#mail-rules): conditions on sender, recipients, subject, headers, size or attachments; actions move, copy, mark read, flag, delete or junk. They sort new INBOX mail before it is announced, and run on a folder on demand.
  - [Download options and storage](Usage#download-options-and-storage): per account and folder, sync on or off, headers only, full bodies only for recent or small mail, the body when you open it, a search on the server, and Free space.
  - [Import and export](Usage#import-and-export): `.eml` and mbox files into a folder, a folder out as mbox, an `.eml` folder tree (such as a MailStore Home or Thunderbird export; a whole mailbox merges into the account's Inbox, Sent, Drafts, Trash and other folders) into a POP3 account and any folder out as such a tree, a message as `.eml`, and your settings without passwords.
  - Print the open message with `⌘P` (Ctrl+P).
  - Full-text search over all stored mail as you type, with filters (`from:`, `to:`, `cc:`, `subject:`, `body:`, `in:`, `account:`, `has:attachment`, `is:unread`, `is:read`, `is:flagged`, `is:answered`, `after:`, `before:`, `newer_than:`, `older_than:`, `larger:`, `smaller:`), `-` to leave out and `OR`, German spellings (`strasse` finds *Straße*), per folder, account or everywhere (Trash and Junk only when named).
  - Desktop notifications for new mail and the unread count on the Dock or taskbar icon.
  - Hermod can be the system's default mail app for `mailto:` links.
- **Writing.**
  - Markdown in a compose window of its own; optionally also sent as HTML.
  - Recipient completion from your contacts and from stored mail.
  - Drafts of encrypted mail are stored encrypted.
  - Undo send, an outbox for mail that could not be sent, several sender identities per account.
  - Named plain-text [signatures](Usage#signatures) per identity, switched in the compose window.
  - `⌘↩` (Ctrl+Enter) sends; mail without a subject asks first. Recipients are chips you can edit and remove from the keyboard.
- **Reading.**
  - HTML mail is sanitised and shown without scripts in a sandbox; mail opens as text unless you choose HTML, and the choice is remembered per sender.
  - Remote images are blocked; load them once, or always for a sender whose domain is verified.
  - Links open only after you confirmed the full address; attachments open with a warning, marked as downloaded.
- **Contacts and calendars** over CardDAV and CalDAV (for example Nextcloud or Radicale): contacts and events can be created and edited offline, recipients complete from the address books, the calendar shows a week (the default), a month or a list, and invitations in mail (iMIP) can be accepted, declined or answered tentatively.
- **Encryption and signatures** through your own GnuPG:
  - OpenPGP (PGP/MIME) and S/MIME (through `gpgsm`): sign, encrypt, verify and decrypt.
  - [Own key setup](Encryption#your-own-key): when you add an account, create an OpenPGP key, import one or use one you have; back it up; import a `.p12` certificate for S/MIME.
  - Recipient keys are pinned; a changed key stops sending until you confirm it.
  - Autocrypt, protected headers (the subject of encrypted mail is hidden), keys looked up on the network only when you ask.
  - DKIM and DMARC of received mail are checked and shown next to the sender.
- **Settings.** Everything is edited in the app: accounts, identities, signatures, rules, security, storage and remote images. `accounts.toml` still exists and holds the same; see [Settings](Settings).
- **Privacy.** No server of its own and no telemetry; passwords are in the system keychain. See [Privacy and security](Privacy-and-Security).
- **Keyboard.** Single-key shortcuts for moving, triage and writing; `?` lists them (see [Usage](Usage#keyboard-shortcuts)).
- **Light and dark** following the system setting, and a compact list density.
- **Platforms.** macOS, Windows and Linux (AppImage and plain binary), all in daily use; see [macOS](macOS), [Windows](Windows) and [Linux](Linux).

## Screenshots

| Main window | Signed and encrypted mail |
|---|---|
| ![Main window](screenshots/main-light.png) | ![Security chips of an encrypted message](screenshots/security-light.png) |
| **Compose** | **Adding an account** |
| ![Compose window](screenshots/compose-light.png) | ![Add-account dialog with discovered settings](screenshots/add-account-light.png) |
| **Calendar** | **Contacts** |
| ![Week view of the calendar](screenshots/calendar-light.png) | ![A contact card](screenshots/contacts-light.png) |
| **Invitation** | **Settings** |
| ![An invitation in the reader](screenshots/invitation-light.png) | ![General settings](screenshots/settings-light.png) |
| **Signatures** | **Mail rules** |
| ![Settings → Signatures](screenshots/settings-signatures-light.png) | ![Settings → Rules](screenshots/settings-rules-light.png) |
| **Rule editor** | **Storage** |
| ![The rule editor](screenshots/rule-editor-light.png) | ![Settings → Storage](screenshots/settings-storage-light.png) |
| **Own key** | **Import** |
| ![The key step of adding an account](screenshots/key-setup-light.png) | ![The summary of a mail import](screenshots/import-export-light.png) |
| **Recipients** | **Dark mode** |
| ![Compose with recipient chips](screenshots/compose-recipients-light.png) | ![The compose window in dark mode](screenshots/compose-recipients-dark.png) |

Every screenshot also exists in dark mode (`-dark.png`), for example [the main window](screenshots/main-dark.png). They show the demo mode with made-up people and accounts (see [Screenshots](Screenshots)).
