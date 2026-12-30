# Settings and the accounts file

Everything Hermod keeps about accounts and preferences is in one TOML file, `accounts.toml`; passwords are not in it but in the [system keychain](Privacy-and-Security#where-your-data-lives). The Settings view changes every key except the account ids, the protocol of an account (IMAP or POP3) and the two test-only keys marked below, and applies changes at once; the sections are General, Accounts, Identities, Signatures, Rules, Security, Storage and Remote images. You can also edit the file by hand while Hermod is not running. Hermod writes it atomically and readable by you only (mode `0600`).

| Platform | File |
|---|---|
| macOS | `~/Library/Application Support/org.fuchss.hermod/accounts.toml` |
| Linux | `~/.config/org.fuchss.hermod/accounts.toml` (or under `$XDG_CONFIG_HOME`) |
| Windows | `%APPDATA%\org.fuchss.hermod\accounts.toml` |

The environment variable `HERMOD_CONFIG` names another file, `HERMOD_DATA_DIR` another [data directory](Privacy-and-Security#where-your-data-lives); the command-line client has flags of the same names. Each accounts file has a keychain entry of its own, so a test setup never sees or replaces your real passwords; type them once for another file. A data directory chosen in Settings → Storage is named in `storage.toml`, see [Where the mail data is](#where-the-mail-data-is).

Dates and times follow the system's regional format, not a setting of Hermod's: on macOS the region and the 24-hour time switch (also when the system language differs from the region, e.g. English with the region Germany), on Windows the regional format and its short time, on Linux `LC_ALL`, `LC_TIME` or `LANG`. Hermod reads them at start; the date and time fields of the event editor use them as well (not the web view's language). `HERMOD_LOCALE` (a language tag such as `en-GB`) replaces them; the UI tests set it. Mail you send keeps the standard date format in its headers and in the "On …, … wrote:" line of replies.

## Example

```toml
[[account]]
id = "work"

[account.imap]
host = "imap.example.org"
port = 993
security = "tls"
username = "ada@example.org"

[account.smtp]
host = "smtp.example.org"
port = 587
security = "starttls"
username = "ada@example.org"

[account.sender]
name = "Ada Lovelace"
email = "ada@example.org"

[account.openpgp]
sign_by_default = true
autocrypt = "mutual"

[[dav]]
id = "cloud"
url = "https://cloud.example.org/remote.php/dav"
username = "ada"

[[identity]]
account = "work"
name = "Ada Lovelace"
email = "ada@example.org"
new_mail_signature = "s1"
reply_signature = "s1"
default = true

[[signature]]
id = "s1"
name = "Work"
text = "Ada Lovelace · Example Org"

[[download]]
account = "work"

[download.policy]
bodies = "full"
max_age_days = 90

[[download.folder]]
name = "Archive"
sync = false

[undo]
seconds = 10
```

## Mail accounts: `[[account]]`

| Key | Type, default | Meaning |
|---|---|---|
| `id` | string, required | Short name of the account, shown in the sidebar. Unique among mail and DAV accounts; it names the account's password in the keychain. Never changes. |

Each account has exactly one of `[account.imap]` and `[account.pop3]`.

**Order.** The mail accounts are listed in the order of their `[[account]]` entries in the file: in the sidebar, the compose window's From list and every other list of accounts. Settings → Accounts moves an account up or down with the *Move up* and *Move down* buttons (keyboard included), which rewrites the file in that order; adding an account puts it last, and editing or removing one keeps the others where they are. A file you wrote keeps its order. When you edit the file by hand, reorder the entries.

### `[account.invitation_calendar]`

Optional. The calendar the answers to the invitations that arrive in this account go to, set in the account's settings (*Calendar for invitations*); without it, they go to the default calendar of Settings → Accounts (`default_calendar` under `[dav.collections]`).

| Key | Type, default | Meaning |
|---|---|---|
| `account` | string | The id of the DAV account the calendar belongs to. |
| `href` | string | The calendar's URL as the server lists it, written like the collections of `[dav.collections]` (path only, no final `/`); another spelling of the same path is read as the same calendar. |

It counts only while the DAV account syncs calendars, the calendar exists, is synced and can be written; otherwise Hermod uses the default calendar and does not fail (the entry stays, and counts again once the calendar is back). The calendar you pick on the invitation itself still wins.

### `[account.imap]` and `[account.pop3]`

| Key | Type, default | Meaning |
|---|---|---|
| `host` | string | Server name. |
| `port` | integer | Usually 993 (IMAP) or 995 (POP3) with `tls`, 143 or 110 with `starttls`. |
| `security` | `"tls"` or `"starttls"` | Implicit TLS, or STARTTLS on a plain connection. `"insecure-plain-loopback"` (no TLS) is accepted only for servers on this computer, for the local test servers; the app marks such accounts as insecure local test connections and never sets it itself. |
| `username` | string | Login name. |

POP3 only:

| Key | Type, default | Meaning |
|---|---|---|
| `leave_on_server` | bool, `true` | Keep downloaded mail on the server; `false` deletes it as soon as it is stored here. |
| `delete_after_days` | integer, unset | With `leave_on_server`: delete mail from the server this many days after the download. |
| `delete_when_deleted_locally` | bool, `false` | With `leave_on_server`: delete mail from the server once it is deleted here (moved to Trash or deleted for good). |

### `[account.smtp]` and `[account.sender]`

Without both, the account can read mail but not send it. SMTP logs in with the account's password.

| Key | Type, default | Meaning |
|---|---|---|
| `smtp.host`, `smtp.port`, `smtp.security`, `smtp.username` | as above | The submission server: usually 465 with `tls` or 587 with `starttls`. |
| `sender.name` | string, unset | Display name, e.g. `Ada Lovelace`. |
| `sender.email` | string | The From address. |

### `[account.openpgp]`

| Key | Type, default | Meaning |
|---|---|---|
| `signing_key` | fingerprint, unset | Own key that signs and that encrypted mail is also encrypted to. Unset: the only secret key with a user ID for the sender address. |
| `sign_by_default` | bool, `false` | New OpenPGP messages start signed. |
| `encrypt_by_default` | bool, `false` | New OpenPGP messages start encrypted; sending unencrypted then needs an explicit choice. |
| `autocrypt` | `"off"`, `"on"`, `"mutual"`; `"on"` | [Autocrypt](Encryption#autocrypt). |

### `[account.smime]`

| Key | Type, default | Meaning |
|---|---|---|
| `certificate` | fingerprint, unset | Own certificate that signs and that encrypted mail is also encrypted to. Unset: the only usable certificate with a secret key for the sender address. |
| `preferred` | bool, `false` | New messages use S/MIME rather than OpenPGP when the recipients' keys do not decide it. |
| `sign_by_default` | bool, `false` | New S/MIME messages start signed. |
| `encrypt_by_default` | bool, `false` | New S/MIME messages start encrypted. |
| `revocation` | `"offline"`, `"online"`; `"offline"` | `online` lets `dirmngr` fetch CRLs from the certificate authorities, which learn whose mail you read and can be slow. |

### `[account.authentication]`

| Key | Type, default | Meaning |
|---|---|---|
| `check_dkim` | bool, `true` | Check DKIM and DMARC of received mail (needs DNS lookups). Without it, no Autocrypt keys are learned and listed senders' remote images do not load on their own. |
| `authserv_id` | string, unset | The authserv-id of your own receiving server (e.g. `mx.example.org`). Only its `Authentication-Results` are shown and trusted; unset: none are. |

## DAV accounts: `[[dav]]`

Contacts (CardDAV) and calendars (CalDAV) of one server, with one login.

| Key | Type, default | Meaning |
|---|---|---|
| `id` | string, required | As for mail accounts; shares their id space. `hermod:local` is reserved (the Local address book). |
| `url` | `https://` URL | The server, the DAV root (e.g. `https://cloud.example.org/remote.php/dav`) or a home set. |
| `username` | string | Login name (HTTP Basic; for Nextcloud with an app password). |
| `contacts` | bool, `true` | Sync the address books. |
| `calendars` | bool, `true` | Sync the calendars. |
| `invitations_by` | `"automatic"`, `"hermod"` or `"server"`; `"automatic"` | Who sends the invitations of your events and your answers to invitations: the calendar server if it schedules for your address, Hermod by mail, or the server always (see Contacts and Calendar, Inviting people). |
| `insecure_plain_loopback` | bool, `false` | Test only: also plain `http://` to this computer, for the local test servers. Set only in the file; the app marks such accounts. |

`[dav.collections]` (under its `[[dav]]`) keeps which address books and calendars are synced and which are the defaults, set in Settings → Accounts (the button at the end of a collection's row opens its dialog). A collection is named by its URL as the server lists it (e.g. `/remote.php/dav/calendars/ada/holidays`), not by its name, which can change. Hermod writes the path only, without a final `/` and with percent-encoding decoded where a path allows it; it reads a full URL or another spelling of the same path as the same collection. Editing the account keeps these choices; another server or user starts them afresh.

| Key | Type, default | Meaning |
|---|---|---|
| `unsynced_address_books` | list of URLs, empty | Address books not synced: Hermod keeps nothing of them. Every other one, also one added on the server later, is synced. |
| `unsynced_calendars` | list of URLs, empty | Calendars not synced. |
| `default_address_book` | URL, unset | The address book new contacts go to (also an address added to contacts from a message). It counts only while it is synced and writable; otherwise, or unset, the first writable one is used, else the Local address book. One account at a time has it, and none while `[contacts] local_default` is set. |
| `default_calendar` | URL, unset | The calendar new events go to, and accepted invitations unless you pick another. Same rules; unset, new events and invitations go to the first writable calendar. |
| `calendar_overrides` | table of URL → settings, empty | Your own settings of a calendar, below. |

`[dav.collections.calendar_overrides."<URL>"]` holds your own settings of one calendar, set in Settings → Accounts, in the calendar's dialog (*In Hermod only*). They stay in this file: the server never hears of them, and no sync changes them. A calendar without any has no entry, and an entry is removed once all are cleared.

| Key | Type, default | Meaning |
|---|---|---|
| `read_only` | bool, `false` | Hermod treats the calendar as read-only although the server would take changes: no new events, no editing, deleting or dragging of its events, no moves into or out of it, it is offered neither as the default nor for invitations. Made read-only while it is the default calendar, `default_calendar` is cleared in the same save (new events then go to the first writable calendar); made writable again, it does not become the default by itself. |
| `color` | `#rrggbb`, unset | Shown instead of the server's colour in the calendar, its event chips and the calendar lists and pickers. Anything else is dropped when the file is read. |
| `name` | string, unset | Shown instead of the server's name everywhere, also by the CLI's `dav collections` and `calendar` listings. Blank: the server's name. |

```toml
[dav.collections.calendar_overrides."/remote.php/dav/calendars/ada/team"]
read_only = true
color = "#3366cc"
name = "Team (shared)"
```

## Identities: `[[identity]]`

Sender addresses of an account (aliases), edited in Settings → Identities. Once an account has identities, they replace its `sender` as the choices in the compose window; without any, the sender is the only identity.

| Key | Type, default | Meaning |
|---|---|---|
| `account` | account id | The account that sends for this identity. |
| `name` | string, unset | Display name. |
| `email` | string | The From address. |
| `new_mail_signature` | signature id, unset | The signature of new mail. Unset, or an id that does not exist: none. |
| `reply_signature` | signature id, unset | The signature of replies and forwards. |
| `default` | bool, `false` | Used for new mail. A reply uses the identity the original was sent to. |

An older file with an inline `signature = "…"` on an identity is converted when Hermod starts: the text becomes a named signature (named after the address) and the file is saved.

## Signatures: `[[signature]]`

Named plain-text signatures, edited in Settings → Signatures. Deleting one clears it from the identities that use it.

| Key | Type, default | Meaning |
|---|---|---|
| `id` | string | `s1`, `s2`, … Given by Hermod; identities refer to it. |
| `name` | string | Shown in the compose window's list; unique, ignoring case. |
| `text` | string | Plain text, put under `-- `. It is never read as Markdown. |

![Settings → Signatures](screenshots/settings-signatures-light.png)

## Rules: `[[rule]]`

[Mail rules](Usage#mail-rules), edited in Settings → Rules, in the order they run. They name folders by Hermod's own folder numbers, which is why they are not part of a settings export and are better edited in the app than by hand.

![Settings → Rules](screenshots/settings-rules-light.png)

| Key | Type, default | Meaning |
|---|---|---|
| `id` | string | 1 to 64 letters, digits, `-` or `_`; unique. Hermod gives one if it is missing. It names the rule in the record of the mail it handled. |
| `name` | string | Shown in Settings. |
| `enabled` | bool, `true` | Off: the rule does not run. Hermod turns a rule off when its folder is deleted and writes why in `problem`. |
| `accounts` | list of account ids, unset | Unset: every mail account. |
| `match` | `"all"`, `"any"`; `"all"` | Whether all or any condition must hold. |
| `stop` | bool, `false` | No later rule runs on a message this one matched. |
| `[[rule.condition]]` | `field` = `from`, `recipient`, `subject` or `header` with `value`, `test` (`contains`, `not-contains`, `equals`, `starts-with`, `wildcard`) and, for `header`, `name`; or `field` = `larger-than` or `smaller-than` with `kilobytes`; or `field` = `has-attachment` | The conditions. |
| `[[rule.action]]` | `action` = `move` or `copy` with `folder`; or `mark-read`, `flag`, `delete`, `junk` | What happens, in this order of effect: flags, copies, then the final move, delete or junk. |

Which rule handled which message is remembered in `rules-applied.json` in the data directory, so a rule does not run twice on a message.

## Download options: `[[download]]`

What an IMAP account downloads, edited in Settings → Storage. An account without an entry downloads everything. POP3 accounts have none.

![Settings → Storage](screenshots/settings-storage-light.png)

| Key | Type, default | Meaning |
|---|---|---|
| `account` | account id | The IMAP account. |
| `[download.policy]`: `bodies` | `"full"`, `"headers"`; `"full"` | `headers`: mail is stored by its header, the body comes when it is opened. |
| `[download.policy]`: `max_age_days` | integer, unset | With `full`: bodies only of mail younger than this. |
| `[download.policy]`: `max_size_kb` | integer, unset | With `full`: bodies only of mail up to this size (as the server reports it). |
| `[[download.folder]]` | `name` (the folder's name on the server), `sync` (bool, `true`), and optionally its own `bodies`, `max_age_days` and `max_size_kb` under `[download.folder.policy]` | Folders that differ from the account. `sync = false` leaves a folder unsynced until it is opened. The INBOX is always synced. |

A change applies from the next sync. A folder you rename in Hermod keeps its entry; one renamed by another program falls back to the account's.

Settings → Storage → Database shows the size of `index.sqlite` (with its write-ahead log) and *Compact database*, which merges the search indexes, empties the log and rebuilds the file without its free pages, so a removed account's space goes back to the disk. It needs free disk space about twice the file's size, waits for a sync step under way, and reports "Compacted: before → after". It changes no setting and no mail.

## Preferences

| Table and key | Type, default | Settings | Meaning |
|---|---|---|---|
| `[notifications] enabled` | bool, `true` | General → Notifications | Desktop notifications for new mail in an INBOX. |
| `[notifications] reminders` | bool, `true` | General → Event reminders | Desktop notifications for the reminders (alarms) of calendar events. |
| `[undo] seconds` | integer, `10` | General → Undo window | How long moves, deletes and sent mail wait before they reach the server; `0` sends at once and leaves nothing to undo. |
| `[reading] mark_read_seconds` | integer, `0` | General → Mark as read | Seconds an opened message stays unread; `0` marks it read when opened. |
| `[appearance] density` | `"comfortable"`, `"compact"`; `"comfortable"` | General → Density | Row height of the message list. |
| `[appearance] mail_layout` | `"stacked"`, `"columns"`; `"stacked"` | General → Mail layout | The message list above the reader (List above message, one line per message) or beside it (Columns). Always written by Hermod; a file without the key opens the list above the message. |
| `[appearance] stacked_list_height` | integer (pixels); not set | Drag the bar between list and reader | Height of the message list above the reader. Not set: 40 % of the window. The list keeps at least 200 px and the reader at least 200 px. |
| `[appearance.message_sort] key`, `descending` | `"date"`, `"from"`, `"subject"`; `"date"`, `true` | Click the From, Subject or Date column header, or *Sort by* next to the folder's name | The order of the message list, the same for every folder; `"from"` sorts by the recipients in Sent and Drafts (`"to"` is read the same way). `descending`: newest first, Z to A; equal keys are newest first. `"unread"` and `"flagged"`, written by earlier versions, read as the default: the list filters by those instead (not saved). Not written while it is the default (newest first). |
| `[appearance] sidebar_width` | integer (pixels); not set | Drag the right edge of the accounts and folders | Width of the sidebar. Not set: 236 px (200 px in a window up to 1100 px wide). Between 160 and 480 px; the list and the reader keep their room in a small window. |
| `[appearance] calendar_view` | `"list"`, `"week"`, `"month"`; `"week"` | General → Calendar view | The view the calendar opens in; switching views in the calendar does not change it. Omitted from the file while it is `"week"`. |
| `[appearance] intro_done` | bool, `false` | Help → Intro tour (Skip or Done) | The first-start intro was finished or skipped, so it no longer opens by itself. |
| `[smart_inbox] all_unread` | bool, `false` | General → All unread | [All unread](Usage#all-unread) stands above the accounts in the sidebar. |
| `[smart_inbox] folders` | `"all"`, `"inboxes"`; `"all"` | General → Look in | Whether All unread lists the inboxes and folders or the inboxes only. |
| `[smart_inbox] leave_out` | list of account ids, empty | General → Accounts | The accounts All unread leaves out. An account added later takes part. The table is omitted from the file while nothing in it differs from the defaults. |
| `[compose] signature_position` | `"below-quote"`, `"above-quote"`; `"below-quote"` | General → Signature in replies | Where the signature goes in a reply or forward. |
| `[discovery] provider_database` | bool, `true` | Accounts → Look up settings in Thunderbird's provider database | Ask Mozilla's ISPDB when the domain publishes no settings. Mozilla learns the domain, never the address. |
| `[contacts] local_default` | bool, `false` | Accounts → On this device → Local's settings → Default | New contacts go to the Local address book. Choosing it clears `default_address_book` of the DAV accounts, choosing one of those clears it. Local is also used when no DAV address book can take new contacts. Omitted from the file while it is `false`. |

## Export and import

Settings → Accounts → *Export settings…* writes a TOML file of this file's contents without passwords, file paths and `[[rule]]`; *Import settings…* reads one. The calendar for invitations of an account comes along (it is ignored where its DAV account or calendar does not exist). Security settings (`[account.openpgp]`, `[account.smime]`, `[account.authentication]`) are never imported: an existing account keeps its own, a new one gets the defaults. See [Usage](Usage#import-and-export).

## Where the mail data is

Settings → Storage → Location shows the [data directory](Privacy-and-Security#where-your-data-lives) in use, with a button to show it in Finder (Explorer, the file manager).

*Move…* asks for a folder and moves the mail data there:

1. Choose an empty folder, or one that holds Hermod data already. Hermod refuses a folder inside the current one (or around it), a folder with other files (Hermod's settings files do not count), one it cannot write to, and one with too little free space.
2. Hermod shows the folder, the space the data needs and the free space, and asks.
3. Open compose windows save their drafts and close; if a draft cannot be saved, the move stops. Then Hermod stops syncing, sending and reminders and copies its mail data. It checks the copy: the same files with the same sizes, and the store opens. Then it names the new folder and restarts on it.
4. The old copy stays where it is. *Remove old copy* deletes it, after asking. It is never removed by itself.

Hermod moves and deletes only its mail data: the store (`index.sqlite` and its `-wal`, `-shm` and `-journal` files), the `blobs` folder, `reminders-fired.json`, `rules-applied.json`, `last-view.json` and the lock file `hermod.lock`. Everything else in the folder stays where it is and is not copied: `accounts.toml`, `storage.toml`, the updater's `updater.json` and `updates` folder, and any file Hermod does not know. On Linux the web view keeps its own data (such as `CacheStorage` and `localstorage`) in the platform's data folder (`~/.local/share/org.fuchss.hermod`), whichever folder holds the mail data; it stays there too. On Windows and macOS the platform keeps settings and data in one folder (`%APPDATA%\org.fuchss.hermod`, `~/Library/Application Support/org.fuchss.hermod`), so after a move away from it those files are still there, and *Remove old copy* keeps them. The folder itself is removed only if nothing else is left in it; otherwise Hermod says which file keeps it. An older Hermod copied the settings files along with the data: in an old copy that is neither the settings folder nor the platform's data folder, the updater's stale files are removed too, and so are an `accounts.toml` and a `storage.toml` that are the same as the ones in use; settings that may belong to another setup stay. An old copy with no Hermod data left is only forgotten.

A folder that holds Hermod data already (for example on a synced drive, or the old copy of an earlier move) may be older than the data in use. Hermod offers two choices:

- *Replace it* copies the current data there. Only Hermod's mail data in that folder is deleted, never its settings files; if it holds other files, Hermod refuses and names one. The data deleted there, contacts in Local included, may be newer than yours. The dialog shows when each last changed and warns when the folder's is newer. *Cancel* is the default button.
- Hermod refuses both while another Hermod process uses that folder, such as `hermod-cli --data-dir`.
- *Use it as is* restarts Hermod on that data and copies nothing. The data Hermod used before stays where it is and is not shown any more, including mail that exists only there (local folders, drafts, unsent mail) and the contacts in Local. It is not offered as an old copy to remove, because it may be the newer one.

*Reset to default location* moves the data back to the platform's folder the same way.

If Hermod or the computer stops during a move, Hermod starts on the old folder: the new folder is only named once the copy is complete and checked. A half copy is marked as unfinished and never used; the next move into that folder removes what the half copy wrote and starts over. Files added there since are kept, and the move refuses until they are gone.

The new folder is readable by you only on macOS and Linux (`0700`). File systems without Unix permissions (FAT, exFAT, some network shares) cannot do that; there the drive's mount options decide who can read the data. On Windows, a folder outside your user profile keeps the permissions of the drive or the folder above it, which may let other users of the computer read your mail; choose a folder only you can open.

The chosen folder is named in `storage.toml` next to `accounts.toml`. It is not part of the accounts file, so a settings export does not carry it. Which folder is used:

1. `HERMOD_DATA_DIR` (or the command-line client's `--data-dir`), if set. *Move…* is off then.
2. The folder in `storage.toml`.
3. The platform's folder.

`hermod-cli` reads `storage.toml` too, so it uses the same folder as the app. If the folder in `storage.toml` is missing (a drive that is not connected), Hermod and `hermod-cli` refuse to start instead of starting empty. Connect the drive, or delete `storage.toml` to use the platform's folder.

## Stored elsewhere

Some choices live in the [store](Privacy-and-Security#where-your-data-lives), not in the file: *Show HTML* and the per-sender Text/HTML choice, the remote-image sender list (and whether images may also load over plain `http`), the pinned recipient keys and the Autocrypt keys of other people.
