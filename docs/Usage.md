# Usage

The main window has three panes: accounts and folders on the left, the message list in the middle and the reader on the right. Calendar, Contacts and Settings open in the same window; every message you write gets a [compose window](#writing-mail) of its own.

## Adding an account

Without an account Hermod shows a welcome page; later, accounts are added from the sidebar footer or from Settings → Accounts.

1. Type your email address. Hermod looks for the server settings, in this order:
   1. the domain's own autoconfig file, over HTTPS only (`autoconfig.<domain>` and `<domain>/.well-known/autoconfig`),
   2. DNS SRV records (RFC 6186 and 8314),
   3. Thunderbird's provider database (ISPDB) at Mozilla, for the domain and then for the domain of its mail exchanger; this step can be switched off in Settings → Accounts,
   4. a probe of `imap.`/`mail.<domain>` on port 993 and `smtp.<domain>` on 465 and 587 (TLS handshake and greeting only, no login).
2. Check the settings. Servers outside your address's domain are listed, and you must confirm that you trust them before the account is saved: a forged autoconfig file must not get your password quietly. Providers that only offer OAuth2 (for example Gmail without an app password) cannot be added yet.
3. Enter the password. It goes to the system keychain, never into a file.

**Enter settings manually** skips the search. Connections always use TLS: implicit TLS (IMAP 993, POP3 995, SMTP 465) or STARTTLS (IMAP 143, POP3 110, SMTP 587); plain connections are not offered. An account without an SMTP server can read but not send.

If the autoconfig file also names a CardDAV or CalDAV server, the DAV form opens prefilled after the mail account is saved.

Accounts are edited and removed in Settings → Accounts. Changing a server outside the sender domain needs the same confirmation, and a new host or user name needs the password again. Removing an account deletes its local mail, its queued changes and its keychain entry.

## IMAP and POP3

- **IMAP:** the INBOX is watched with IDLE, other folders are polled. Mail is synced newest first, INBOX first, in batches, so the app stays usable during a first sync of a large mailbox. QRESYNC and CONDSTORE are used where the server has them.
- **POP3:** mail is downloaded into local folders (Inbox, Sent, Drafts, Trash, Archive) and polled. By default it stays on the server; per account you can instead delete it right after download, after a number of days, or once you deleted it in Hermod. Nothing is deleted on the server before it is safely stored locally. Sent mail and drafts of a POP3 account stay on this computer.

Each account in the sidebar shows its connection state. When a server is unreachable, Hermod retries with increasing pauses and shows how many changes are waiting.

## Reading mail

- Click a message or move with `J`/`K` or the arrow keys. A message counts as read when you open it, or after a delay you set in Settings → General.
- Mail with an HTML part opens as text unless you turn on **Show HTML** in Settings → General; the Text/HTML switch in the reader remembers your choice per sender. HTML is cleaned of scripts and shown in a sandbox.
- **Remote images** are blocked. *Load once* fetches them for this message; *Always for this sender* adds the sender (or its domain) to a list, and its images then load on their own, but only when the message's domain is verified by DKIM/DMARC (a forged sender must not trigger them). Images of encrypted mail never load on their own; decrypted mail never loads them at all. Hermod fetches the images itself, never the web view. The list is in Settings → Remote images.
- **Links** open in your browser after a dialog showing the full address, with a warning when the link text names a different host. `mailto:` links open a compose window.
- **Attachments** can be saved (one or all). Documents, pictures, audio, video, calendars and contacts can also be opened with the system's app; anything else (programs, scripts, archives, web pages, attached messages) is only saved, after a warning. Opened and saved files are marked as downloaded (macOS quarantine, the Windows zone identifier), so the system's protections apply; legacy Office files (`.doc`, `.xls`, `.ppt`, `.rtf`) are opened only where that mark exists.
- The chips below the sender show [signatures, encryption and the domain check](Encryption.md).
- *Add sender to contacts* next to the sender opens a new contact card.

## Triage

Archive (`E`), Junk (`!`; in Junk it means *not junk*), Delete (`⌫`), Move (`V`), Flag (`S`) and Read/Unread (`U`) work on the selected messages; `⇧J`/`⇧K` extend the selection and `⌘A` selects all. Messages can also be dragged onto a folder. After an action the next message is selected.

Moves, deletes and sent mail wait for the undo window (10 seconds by default, Settings → General) before they reach the server; the toast offers **Undo** until then. A value of 0 sends changes at once.

Archive and Junk use the server's special-use folders.

## Folders

Right-click a folder, or press `⇧F10` or the context-menu key on it, to create a subfolder, rename it or delete it. INBOX and special-use folders cannot be renamed or deleted. Deleting a folder moves its mail to Trash first. Folder changes work offline and are replayed in order; POP3 folders are local.

## Search

Type in the search box (`/`). Words are matched as prefixes against subject, sender, recipients and the text. Filters become chips:

| Filter | Finds |
|---|---|
| `from:anna` | mail from a sender containing *anna* |
| `to:`, `subject:` | likewise for the recipients or the subject |
| `has:attachment` | mail with attachments |
| `is:unread`, `is:flagged` | unread or flagged mail |
| `after:2026-01-01`, `before:2026-06-30` | mail by date |

Search in the current folder, the account or everywhere, sorted by date (paged) or by best match (one page of at most 500 hits). Decrypted text is never indexed, so the content of encrypted mail cannot be found. A query is limited to 500 characters or 32 words.

## Writing mail

`C` writes a new message, `R` replies, `⇧R` replies to all and `F` forwards. The compose window is independent of the main window: you can keep reading, and keep several drafts open.

- The text is **Markdown**: it is sent as written in the plain-text part. *Also send as HTML* adds an HTML version rendered from it. Raw HTML in the Markdown is escaped.
- Recipients complete from your address books and from the addresses in stored mail.
- **From** picks the identity; with several identities a reply comes from the address the mail was sent to. The identity's signature goes in under `-- `, below the quote or above it (Settings → General).
- Attach files with the paperclip; forwarding keeps the original's attachments.
- Sign and Encrypt switch protection on; see [Encryption](Encryption.md#writing).
- `⌘↩` sends (Ctrl+Enter on Linux and Windows).

**Drafts** save themselves 2.5 seconds after the last change and when the window closes, locally and in the server's Drafts folder. A draft of encrypted mail, or of a reply to encrypted mail, is encrypted to your own key before it is stored. The Drafts folder lists them; *Discard* asks first.

**Sending.** Sent mail first goes to the outbox and waits for the undo window; *Undo* opens it again. Mail the server refused stays in the outbox with the reason, to be edited, retried or discarded. If the connection broke after the server took the message, Hermod does not send it again on its own: it may have been delivered, so you decide. A copy goes to the Sent folder.

## Keyboard shortcuts

Press `?` in the main window for the list.

| Keys | Action |
|---|---|
| `J` / `↓`, `K` / `↑` | Next, previous message |
| `⇧J`, `⇧K` | Extend the selection |
| `⌘A` (Ctrl+A) | Select all |
| `Esc` | Clear the selection |
| `E` | Archive |
| `!` | Junk, or not junk in Junk |
| `⌫` | Delete |
| `V` | Move to a folder |
| `S` | Flag or remove the flag |
| `U` | Mark as unread or read |
| `C` | New message |
| `R`, `⇧R`, `F` | Reply, reply all, forward |
| `/` | Search |
| `A` | Calendar |
| `P` | Contacts |
| `N` | New event or contact (in Calendar or Contacts) |
| `⌘,` (Ctrl+,) | Settings |
| `?` | The shortcut list |

## Notifications and the unread badge

Hermod shows a desktop notification for new mail in an INBOX, from IDLE, a sync or a POP3 poll: sender and subject only, never body text. More than three new messages within a few seconds become one "N new messages". The first sync of an account, mail you already read, older mail moved into an INBOX and Hermod's own sent mail and drafts are never announced. Clicking a notification brings Hermod to the front; it does not open the message.

The Dock icon (macOS) or the launcher (Linux desktops with a badge API) shows the unread count of all INBOXes, Windows a red dot on the taskbar icon. Notifications are switched off in Settings → General.

## Opening `mailto:` links

Hermod handles `mailto:` links (RFC 6068: to, cc, bcc, subject, body, in-reply-to; attachments, `from` and other headers are ignored) by opening a prefilled compose window; a second launch hands its link to the running instance. No program may make itself the default mail app, so you choose it once:

- macOS: Apple Mail → Settings → General → Default email reader → Hermod (needs the app bundle).
- Windows: Settings → Apps → Default apps → Hermod.
- Linux: `xdg-mime default <Hermod's .desktop file> x-scheme-handler/mailto`.

## Settings

Settings (`⌘,` or the gear in the sidebar footer) has the sections General, Accounts, Identities & signatures, Security and Remote images. Every change applies at once. All of it is stored in the accounts file; the [Settings reference](Settings.md) lists every key.
