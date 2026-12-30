# Usage

The main window has three parts: accounts and folders on the left, the message list above and the reader below it (**List above message**, like Thunderbird's classic view), each message on one line with sender, subject and date. Settings → General → Mail layout can put the list beside the reader instead (**Columns**, two lines per message). Drag the bar between list and reader to change the list's height, or focus it and use the arrow keys; a double click gives back the default height. Hermod remembers the layout and the height. Drag the right edge of the accounts and folders on the left to make them wider or narrower (or focus it and use the left and right arrow keys; a double click gives back the default width); the width is kept in both layouts. Calendar, Contacts and Settings open in the same window; every message you write gets a [compose window](#writing-mail) of its own, and a message can be read in a [window of its own](#message-windows).

The sidebar footer shows whether your accounts are up to date, with **Sync now** next to it. Below are the switches between **Mail** (`⌘1`), **Calendar** (`⌘2`, shown once a [DAV account](Contacts-and-Calendar) has synced calendars) and **Contacts** (`⌘3`, shown once a DAV account has synced address books or the [Local address book](Contacts-and-Calendar#the-local-address-book) has a contact; `⌘3` always opens it), then **Help** (`?` icon) and **Settings** (gear). Only one of mail, calendar, contacts and settings is shown at a time: choosing a folder, Calendar or Contacts, by click or by key, closes the settings, whose changes are already saved.

## First start and help

On the first start, with no account yet, a short intro opens: add your account, make Hermod the app for `mailto:` links, and the main keyboard shortcuts. **Skip** or **Done** closes it for good (it is remembered in the accounts file); **Help → Intro tour** shows it again, and so does **Take the intro tour** on the welcome page.

The **Help** menu in the sidebar footer has **Keyboard shortcuts** (also `?`), **Documentation** (opens these pages in your browser, after the usual confirmation of the address), **Intro tour** and **About Hermod** (version and license).

## Where Hermod opens

Hermod opens with the view it was closed with: the mail folder and its selected message, [All unread](#all-unread), the calendar or the contacts. If the message is gone by then, deleted or moved from another device, nothing is selected; if the folder or its account is gone, the first Inbox opens. An unread message shown again this way stays unread until you click it. A search, a filter and an open settings page do not come back.

## Adding an account

Without an account Hermod shows a welcome page and the intro; later, accounts are added in Settings → Accounts. The welcome page can also **Import settings…** exported by another Hermod (as Settings → Accounts does).

1. Type your email address. Hermod looks for the server settings, in this order:
   1. the domain's own autoconfig file, over HTTPS only (`autoconfig.<domain>` and `<domain>/.well-known/autoconfig`),
   2. DNS SRV records (RFC 6186 and 8314),
   3. Thunderbird's provider database (ISPDB) at Mozilla, for the domain and then for the domain of its mail exchanger; this step can be switched off in Settings → Accounts,
   4. a probe of `imap.`/`mail.<domain>` on port 993 and `smtp.<domain>` on 465 and 587, then of the domain's first two mail exchangers on the same ports (TLS handshake with a valid certificate and greeting only, no login). The mail exchanger helps hosted domains whose own names carry only the hoster's certificate: it is offered as a server outside your domain, to be confirmed.
2. Check the settings. Servers outside your address's domain are listed, and you must confirm that you trust them before the account is saved: a forged autoconfig file must not get your password quietly. Providers that only offer OAuth2 (for example Gmail without an app password) cannot be added yet.
3. Enter the password. It goes to the system keychain, never into a file.
4. **Add account** logs in to the incoming and then to the sending server first. If a login fails, nothing is saved: the form stays open and names the server, so you can correct the settings, or choose **Add without checking** (for a server that is down right now). Closing the dialog during the check calls it off.

The account is named after your address by default; you can change the name in the form. Names are unique: a second account for the same address (say IMAP and POP3) needs a different name.

**Enter settings manually** skips the search. Connections always use TLS: implicit TLS (IMAP 993, POP3 995, SMTP 465) or STARTTLS (IMAP 143, POP3 110, SMTP 587); plain connections are not offered. An account without an SMTP server can read but not send.

If the autoconfig file also names a CardDAV or CalDAV server, the DAV form opens prefilled after the mail account is saved.

Accounts are edited and removed in Settings → Accounts. Changing a server outside the sender domain needs the same confirmation, and a new host or user name needs the password again. A changed server, port, security, user name or password is tried first, as in step 4; **Save without checking** saves the account all the same. Removing an account deletes its local mail, its queued changes and its password in the keychain. A large account (tens of thousands of messages) takes a while: the dialog shows how many messages and mail files are deleted so far, and the rest of Hermod stays usable meanwhile. The account leaves `accounts.toml` first; if Hermod is stopped midway, the account is gone from the lists and only unlisted leftovers of its data remain (mail files nothing refers to are swept at the next start).

## IMAP and POP3

- **IMAP:** the INBOX is watched with IDLE, other folders are polled. Mail is synced newest first, INBOX first, in batches, so the app stays usable during a first sync of a large mailbox. QRESYNC and CONDSTORE are used where the server has them.
- **POP3:** mail is downloaded into local folders (Inbox, Sent, Drafts, Trash, Archive) and polled. By default it stays on the server; per account you can instead delete it right after download, after a number of days, or once you deleted it in Hermod. Nothing is deleted on the server before it is safely stored locally. Sent mail and drafts of a POP3 account stay on this computer.
- **Very large mail:** providers usually cap mail at 20 to 50 MB, so this rarely happens. Hermod does not download mail over 64 MiB (IMAP) or 256 MiB (POP3) by itself; see [Large mail](#large-mail) below.

Each account in the sidebar shows its connection state. When a server is unreachable, Hermod retries with increasing pauses and shows how many changes are waiting.

## Reading mail

- Click a message or move with `J`/`K` or the arrow keys. A message counts as read when you open it, or after a delay you set in Settings → General.
- **The message list** above the reader is a table, as in classic mail clients: unread (●), flag (⚑), From, Subject, attachment (📎), answered (↩) and Date. In Sent and Drafts the From column is **To** and shows the first recipient's name (else address) and how many more (`Ann +2`). Dates are the time for today's mail, day and month for this year's, else the full date, in your regional format. A click on a row's dot or flag marks that message read or unread, flags or unflags it, without opening it; `U` and `S` do the same for the selection.
- **Sorting:** the list is newest first. Click the From (To), Subject or Date header to sort by it, and again to turn the order round; the sorted column shows an arrow. From, To and Subject start from A to Z. Beside the reader (no column headers) the *Sort by* menu and the arrow button under the search box do the same. Names and subjects sort without case and accents, subjects without `Re:`, `Fwd:`, `AW:` and the like; equal ones stay newest first. The order is the same for every folder (in Sent and Drafts the From order sorts by recipient) and is kept; search results keep the search's own order.
- **Filtering:** the ●, ⚑ and 📎 headers (beside the reader, the three buttons next to the sort menu) show only unread, flagged or messages with attachments; several together show only messages that have all of them. An active filter glows, the hint next to the quick filter says *Filtered: unread, flagged*, and a list it empties says so with a button to show all. Filters stay on from folder to folder until Hermod closes; search results are not filtered. A message you mark read in the list of the unread (or unflag in that of the flagged) stays while it is selected and leaves once you move on, so rows do not vanish under the pointer.
- **Quick filter:** the *Filter this folder* field next to the search box (above the reader: left of it; beside the reader: under it) narrows the open folder as you type: a message stays when every word you type starts a word of its sender, recipients or subject, without case or accents (`mara atl` finds Mara Lindqvist's mail about Atlas). It does not look into the text of a message; that is what the search is for. The list keeps its order and the icon filters, which combine with it. `Esc` or the × clears it, `↓` moves on to the first message, and opening another folder starts without it. Screen readers hear how many messages match.
- The list has no title: the folder selected in the sidebar is the one it shows.
- Mail with an HTML part opens as text unless you turn on **Show HTML** in Settings → General; the Text/HTML switch in the reader remembers your choice per sender. HTML is cleaned of scripts and shown in a sandbox.
- **Plain text tidies up for reading**: lines that only draw a separator (such as `──────` or `=====`) show as a thin rule, and a run of empty lines as one. The stored message stays as it is; **View source** shows it.
- **Your own Markdown** shows formatted (bold, italics, lists, links, code, quotes, headings, tables) when you wrote the message in Hermod: in Sent and Drafts, and a mail to yourself in the Inbox while its copy is in Sent. The Markdown/Formatted switch shows the source as you wrote it. Everything else in plain text, including mail that only claims to come from your address, shows as text. The formatted view is cleaned and sandboxed like HTML mail: raw HTML in the Markdown stays text, links ask first and remote images stay blocked. The signature check is about the message as sent; formatting only changes the view.
- **Remote images** are blocked. *Load once* fetches them for this message; *Always for this sender* adds the sender (or its domain) to a list, and its images then load on their own, but only when the message's domain is verified by DKIM/DMARC (a forged sender must not trigger them). Images of encrypted mail never load on their own; decrypted mail never loads them at all. Hermod fetches the images itself, never the web view. The list is in Settings → Remote images.
- **Links** open in your browser after a dialog showing the full address, with a warning when the link text names a different host. `mailto:` links open a compose window.
- **Attachments** can be saved (one or all). Documents, pictures, audio, video, calendars and contacts can also be opened with the system's app; anything else (programs, scripts, archives, web pages, attached messages) is only saved, after a warning. Opened and saved files are marked as downloaded (macOS quarantine, the Windows zone identifier), so the system's protections apply; legacy Office files (`.doc`, `.xls`, `.ppt`, `.rtf`) are opened only where that mark exists.
- The badges beside the sender show [signatures, encryption and the domain check](Encryption).
- **Addresses** (the sender, To and Cc) open a menu: *Add to contacts…* (a new card with the name and the address, in the default address book or Local), *Edit contact* for an address that belongs to a contact, *New message to…* and *Copy address*. See [Contacts and calendar](Contacts-and-Calendar#contacts).

### All unread

One list of the unread mail of all accounts, above them in the sidebar with its count. It is off at first: Settings → General → **All unread** switches it on. **Look in** chooses *Inboxes and folders* or *Inboxes only*, and **Accounts** leaves accounts out. Junk, Trash, Sent, Drafts and Archive (every folder with such a name) and the folders inside them never take part, nor do Gmail's Important and All Mail, which show mail of other folders again, nor folders that are not synced (see [Download options](#download-options-and-storage)).

- Two more columns name each message's account and folder. A folder inside others shows its path; a long one loses its start, and the tooltip has all of it. Beside the reader and in a narrow window both are one label, `Work · Atlas`.
- A message you read stays in the list until you open another folder; the calendar, the settings or a search do not count as one. Then it is gone from All unread. Its own folder keeps it as always.
- **Move…** and dragging work for messages of one account at a time. Archive, Junk, Delete and the marks also work across accounts, each message in its own.
- A mail that reached two of your accounts is listed twice, once for each.

### Message windows

Double-click a message in the list (in either layout), press `⌘O` (Ctrl+O on Linux and Windows) or use **Open in new window** in the reader toolbar to read it in a window of its own. The window shows the same reader as the pane, with signatures, the domain check, attachments, invitations and remote images under the same rules, and the same actions: reply, reply all, forward, mark as read or unread, flag, archive, junk, move, delete, save and print. The window title is the subject.

Each message opens in one window only: opening it again brings its window to the front. Moving or deleting the message in its window closes the window, and the main window confirms the action with **Undo**. If the message is moved or deleted elsewhere (in the main window, or by another client on the server), its window says that it is gone; if the move or delete is undone, the window shows the message again. A double-click on a draft (a message in Drafts, for example in a search) opens it in a compose window instead.

### Large mail

Hermod never downloads a message above 64 MiB (IMAP) or 256 MiB (POP3) by itself. Providers typically cap mail at 20 to 50 MB, so this rarely matters.

- **IMAP:** the message is listed by its header (sender, subject, date). The reader shows its size and **Download (N MB)**. It is never downloaded automatically, not by the [download options](#download-options-and-storage) and not when Hermod fills in missing bodies.
- **POP3:** the message stays on the server, and Hermod never deletes it there. It is listed in the Inbox with its sender and subject (read with `TOP`) or, if the server does not tell them, as "Message too large: N MB", and it counts as new mail. Open it and press **Download**. Once it is stored, the account's deletion options apply as for any other message. If the server no longer has it, Hermod says so.
- **Downloading by hand** takes up to 2 GiB. It is streamed to disk and shows its progress with **Cancel**; a cancelled or failed download changes nothing.
- **Above 256 MiB** (possible only after a download by hand) a message is never loaded whole. The reader shows its first 8 MiB with a note and no attachments, and the sender checks (DKIM, Autocrypt) are skipped. **Save as .eml** streams the stored message to the file, so you can open all of it in another app. Folder export leaves such a message out of the mbox file and lists it in the report.

![A message too large to download by itself, with its size and the Download button](screenshots/reader-large-light.png)

*The demo lowers the limits to 4 MB so that its large mail stays small; with a real account the reader shows the same for mail above 64 MiB (IMAP) or 256 MiB (POP3).*

## Triage

Archive (`E`), Junk (`!`; in Junk it means *not junk*), Delete (`⌫`), Move (`V`), Flag (`S`) and Read/Unread (`U`) work on the selected messages; `⇧J`/`⇧K` extend the selection and `⌘A` selects all. Messages can also be dragged onto a folder of the same account on the left: dragging a selected message takes the whole selection along (the pointer shows the subject, or how many messages), the folder under the pointer lights up, and the move gets **Undo** like any other. The folder the messages are in and the folders of other accounts do not take them. After an action the next message is selected.

Right-click a message, or press `⇧F10` or the context-menu key on the focused one, for its menu: **Open in new window**, **Reply**, **Reply all**, **Forward**, **Mark as read** or **unread**, **Flag**, **Move to…**, **Archive** (when the account has an Archive folder and the mail is not in it) and **Delete**. On a message that is part of a selection of several, the menu acts on all of them (answering and opening a window then need a single message); on any other message it selects that one. The arrow keys move through the menu, `Enter` chooses, `Esc`, a click elsewhere or scrolling closes it.

Moves, deletes and sent mail wait for the undo window (10 seconds by default, Settings → General) before they reach the server; the toast offers **Undo** until then. A value of 0 sends changes at once.

Archive and Junk use the server's special-use folders.

## Folders

A folder with folders inside has a chevron at the right of its row, like an account: click it to collapse or expand the folder (or focus the folder and press `←` or `→`). A collapsed folder shows the unread count of itself and everything inside it. Hermod remembers which folders are collapsed. The selected folder stays selected when it is hidden by a collapse.

Right-click a folder, or press `⇧F10` or the context-menu key on it, to create a subfolder, rename it or delete it. **Mark all as read** there marks every message of the folder read, also those the list has not shown yet; the unread count goes at once, and the change reaches the server like any other (queued while offline, one command for the folder). It is greyed out while the folder has no unread mail. **Clear spam**, in the menu of the Junk (or Spam) folder only, moves all its mail to Trash; the toast offers **Undo** as for any move. It is greyed out while the folder is empty or the account has no Trash folder. INBOX and special-use folders cannot be renamed or deleted, nor can a folder that holds one of them. Deleting a folder deletes the folders inside it too, the deepest first; the confirmation says how many there are and how many messages they hold. The mail of every deleted folder is moved to Trash first (deleted for good on an IMAP account without a Trash folder). If new mail reached one of these folders on the server before the delete did, that folder and the folders it is inside stay, and their mail comes back from Trash. Folder changes work offline and are replayed in order; POP3 folders are local.

## Search

Type in the search box (`/`, `⌘F` or `⌘K`; Ctrl+F or Ctrl+K on Windows and Linux). It searches as you type, a quarter of a second after you stop, once the last word has two letters; `↩` searches at once, `↓` moves on to the first hit and `Esc` goes back to the folder. Words are matched as prefixes against subject, sender, recipients and the text, every word must match, and German spellings meet: `strasse` finds *Straße* and `Mueller` finds *Müller* (and the other way round). Filters become chips:

| Filter | Finds |
|---|---|
| `from:anna` | mail from a sender containing *anna* |
| `to:`, `subject:`, `body:` | likewise for the recipients, the subject or the text |
| `cc:` | likewise for the recipients: To and Cc are indexed together, so it finds what `to:` finds |
| `has:attachment` | mail with attachments |
| `is:unread`, `is:read`, `is:flagged`, `is:answered` | unread, read, flagged or answered mail |
| `after:2026-01-01`, `before:2026-06-30` | mail by date; `after:2026-03` and `before:2026` take a month or a year (from its first day) |
| `newer_than:3d`, `older_than:1y` | mail by age: `d` days, `w` weeks, `m` months, `y` years |
| `larger:10M`, `smaller:100k` | mail by size in bytes, `k` (KiB), `M` (MiB) or `G` (GiB) |
| `in:inbox`, `in:"Sent Items"` | mail in a folder, by its name, its path (`in:Archive/2026`) or its role (`inbox`, `sent`, `drafts`, `trash`, `junk`, `archive`) in every account; a name no folder has is reported at the box |
| `account:work` | mail of one account, by its id |

While you type, the box suggests: focused while empty, your recent searches and every filter with what it finds; in a word, the filters it starts (`fr` offers `from:`); after a filter's colon, its values: contacts after `from:`, `to:` and `cc:`, folders and roles after `in:`, accounts after `account:`, dates after `after:` and `before:`, and the choices of `is:`, `has:`, `newer_than:` and the like. `↑` and `↓` pick a suggestion, `↩` or `Tab` takes it (`Tab` takes the first while you type a word), `Esc` closes the list. Nothing is picked until you press an arrow key, so `↩` still searches what you typed. The `?` button at the end of the box lists the filters; picking one adds it.

Screen readers hear how many results a search found. To narrow just the open folder by sender, recipients or subject without searching, use the quick filter next to the box (see [Reading mail](#reading-mail)).

A `-` in front leaves out: `-draft`, `-"weekly report"`, `-from:anna`, `-is:unread`. `OR` (in capitals) between two words or quoted phrases finds either and binds tighter than the space: `invoice march OR april` is *invoice* and (*march* or *april*). Anything else, `OR` next to a filter and unknown filters included, is searched as text.

Trash and Junk are left out of a search of the account or of everything, unless `in:trash` or `in:junk` names them; searching in Trash or Junk itself finds their mail. Beyond one folder, each hit names its folder (a column above the reader, beside the sender next to it). While a search is shown, the hits load again shortly after a sync changed mail.

**On the server** (next to the scope buttons) asks the IMAP servers instead: it finds mail whose body is not stored here, see [Download options and storage](#download-options-and-storage). It applies to one query; the next one searches locally again. The servers know `from:`, `to:`, `cc:`, `subject:`, `body:`, `is:unread`, `is:flagged`, `after:`, `before:` and `has:attachment`; `OR`, `-` and the other filters work only in the search here.

Search in the current folder, the account or everywhere, newest first (paged) or by best match (one page of at most 500 hits; a word in the subject counts most, then the sender, the recipients and the text). Decrypted text is never indexed, so the content of encrypted mail cannot be found. A query is limited to 500 characters or 32 words.

The command line searches the same way: `hermod-cli search 'from:anna -is:read' --scope account --account work --sort date` (`--scope everywhere`, `account` or `folder` with `--mailbox INBOX`; `--sort relevance` is the default there).

## Writing mail

`C` writes a new message, `R` replies, `⇧R` replies to all and `F` forwards. A new message is from the account of the open folder (the first account that can send if that one cannot), with that account's default identity and signature. The compose window is independent of the main window: you can keep reading, and keep several drafts open.

![The compose window with two recipients as chips](screenshots/compose-recipients-light.png)

- The text is **Markdown**: it is sent as written in the plain-text part, marked as Markdown (a `hermod-markup="markdown"` parameter other mail clients ignore), so Hermod shows your own mail formatted again. Tables are written with pipes (`| a | b |`, then `|---|--:|`; a colon aligns the column). *Also send as HTML* (off by default) adds an HTML version rendered from it for the recipients. Raw HTML in the Markdown is escaped.
- Recipients complete from your address books and from the addresses in stored mail.
- **From** picks the identity from a compact list (type its first letter to jump to it); with several identities a reply comes from the address the mail was sent to.
- The **Signature** list in the footer swaps the [signature](#signatures) in place.
- Attach files with the paperclip; forwarding keeps the original's attachments.
- Sign and Encrypt switch protection on; the OpenPGP/S/MIME switch appears only when both can be used for the message. Without an own key only Encrypt works, and you cannot read that message yourself afterwards. See [Encryption](Encryption#writing).
- `Enter` never sends, in any field. `⌘↩` sends (Ctrl+Enter on Linux and Windows). Sending without a subject asks first; typing a subject answers the question.
- **Recipients** are chips. Typing an address and then `Enter` (or a comma) turns it into a chip; with the suggestion list open, `Enter` or `Tab` takes the highlighted one. With the cursor at the start of the field, `←` moves to the chips; then `←`/`→` step between them, `Enter` or `F2` (or a double click) edits one, `Delete` or `Backspace` removes it. `Backspace` in the empty field takes the last chip back.

**Drafts** save themselves 2.5 seconds after the last change and when the window closes, locally and in the server's Drafts folder. With an own key (OpenPGP, or S/MIME if that is the message's scheme) every draft is encrypted to it before it is stored, whether or not the message will be encrypted; without one, drafts are saved unencrypted (see [Encrypted drafts](Encryption#encrypted-drafts)). The Drafts folder lists them; *Discard* asks first.

**Sending.** Sent mail first goes to the outbox and waits for the undo window; *Undo* opens it again. Mail the server refused stays in the outbox with the reason, to be edited, retried or discarded. If the connection broke after the server took the message, Hermod does not send it again on its own: it may have been delivered, so you decide. A copy goes to the Sent folder.

### Signatures

Signatures are plain text with a name, kept in Settings → Signatures; what you type is never read as Markdown. Each identity (Settings → Identities) has one signature for new mail and one for replies and forwards, or none. The signature goes in under `-- `, below the quote or above it (Settings → General → Signature in replies).

In the compose window, changing **From** switches to that identity's signature, unless you picked one by hand; the **Signature** list swaps it in place. A signature you edited in the text is not found again, so picking another one adds it. A forwarded copy of the original's signature is left alone.

An identity's old inline `signature` is moved into a named signature the first time this version starts.

![Settings → Signatures](screenshots/settings-signatures-light.png)

## Printing

`⌘P` (Ctrl+P on Linux and Windows), or the print button in the reader toolbar, prints the open message: subject, sender, recipients, date and the body as shown. Remote images print only if you already loaded them. It opens the system's print dialog.

## Mail rules

Rules sort mail by itself. Settings → Rules lists them in the order they run; each has a name and an on/off switch, can be moved up or down, and is edited in a dialog. A rule has:

- **Accounts:** all, or the ones you choose.
- **Conditions,** with *all of them* or *any of them* to match: From, To or Cc, Subject, a header field you name (such as `List-Id`), larger or smaller than a number of KB, has attachments. Text conditions are case-insensitive and test *contains*, *does not contain*, *is*, *starts with* or *matches* (a pattern with `*` and `?`).
- **Actions:** move or copy to a folder, mark as read, flag, delete (move to Trash) or mark as junk. Moving, copying and the rest of a rule's folders need the rule to apply to one account only.
- **Stop processing more rules** for a message the rule matched.

Rules run on new mail in an INBOX, after it is stored and before it is announced: mail a rule moved, deleted or marked read causes no notification. Mail of the first sync or from before the last one is not touched. A rule never runs twice on the same message, also after a re-download. Within one message flags are set first, then copies are made, and a move, delete or junk ends the processing of that message. The changes go through the same queue as your own, so they work offline.

**Run rules now** in a folder's menu runs the rules on all of its mail; it reports how many messages were handled, and **Undo** takes the run back unless it set flags. *Create rule from this message…* in the reader's toolbar starts a rule from the sender.

If the folder of a rule is deleted, the rule is turned off and says why. Rules on other folders than the INBOX do not run by themselves; conditions on the body are not available.

![The rule editor](screenshots/rule-editor-light.png)

![Settings → Rules with one rule](screenshots/settings-rules-light.png)

## Import and export

- **Import mail…** in a folder's menu reads `.eml` files or an mbox file (with the flags and dates in them) into that folder. On an IMAP account the mail is uploaded in the background and appears after the next sync; in a POP3 account it is stored here. Messages already in the folder (by Message-ID) are reported, not imported twice, and so are those over 64 MiB. A report lists what was skipped. Imported mail is never announced and rules do not run on it; it has no verified sender, so the domain check shows nothing for it.
- **Import .eml folder tree…** in the menu of a POP3 account (or **Import .eml folder tree here…** in the menu of one of its folders) reads a directory of `.eml` files, such as one mailbox of a MailStore Home or Thunderbird export. The directory becomes a folder at the top of the account (or inside that folder), and every directory below it a folder inside, nested the same way; a folder may hold mail and folders at once. A folder of the same name is reused, a directory `X.sbd` (as Thunderbird keeps the folders inside `X`) counts as `X`, and a directory named `Inbox` at the top goes into the Inbox.
  - **A whole mailbox** is merged into the account instead: when the directory you pick for **Import .eml folder tree…** (at the top of the account, not inside a folder) directly holds an `Inbox` directory (any case, or `Posteingang`), it becomes no folder of its own. Its `Inbox` goes into the account's Inbox, with the folders inside it below the Inbox, and mail directly in the picked directory goes there too. Its `Sent`, `Drafts`, `Trash`, `Junk` and `Archive` directories go into the account's folders of those kinds; common other names count as well (`Sent Items`, `Sent Messages`, `Deleted Messages`, `Spam`, `Archives`, and German ones such as `Gesendet`, `Entwürfe`, `Papierkorb`, `Gelöscht`). Every other directory becomes a folder at the top of the account, and a folder of the same name is reused. **Import .eml folder tree here…** never merges: the tree stays a folder inside the one you chose. The report says when a tree was merged.
  - All imported mail is marked as read and sorted by its `Date` (without a usable one by MailStore's `X-MailStore-Date`, else the date of its topmost `Received` field, else the file's time), and it is indexed for search. Mail the account already has anywhere (the same Message-ID and content, or the same content without a Message-ID; LF and CRLF copies count as the same) is left out, so running the import again after a cancel or a crash only adds the rest. A copy Thunderbird kept of mail this account downloaded counts as the same mail too: the fields Thunderbird adds (`X-Mozilla-Status`, `X-Mozilla-Status2`, `X-Mozilla-Keys`, `X-Account-Key`, `X-UIDL`), its `>From ` escapes and an mbox `From ` line at the top are set aside for the comparison. A MailStore export of such mail also counts as the same when it has the same Message-ID and every header field of the account's copy with the same value: the fields MailStore, Thunderbird and Hermod's import add (`X-MailStore-…`, `X-Mozilla-…`, `X-Account-Key`, `X-UIDL`) are set aside, and the body is not compared, as MailStore may encode it anew. Mail with the same Message-ID but another value of a field both copies have (such as `Subject` or `Date`) is imported; so is, within one import, a second file of the same Message-ID unless its fields (those added set aside) and its body are the same, as when one export holds the same mail in two folders. Imported mail keeps its bytes, without such an mbox `From ` line. Files that are not mail, over 64 MiB or unreadable are left out, and the report at the end lists them with their paths. Only POP3 accounts offer this: their folders live on this computer, so nothing is uploaded.
- **Export as .eml folder tree…** in any folder's menu asks for a directory and writes the folder there as a directory of `.eml` files, with a directory inside for each folder inside it, which **Import .eml folder tree…** reads back. Each file holds the stored bytes (without the `Authentication-Results: import.hermod.invalid` line Hermod puts on top of imported mail, which no exported or saved mail has) and carries the message's date as its modification time. Like a folder export, mail whose body is not stored here is skipped and reported, and a cancelled export leaves nothing behind.
- **Export folder…** writes the folder to an mbox file, with the stored bytes of every message, encrypted mail still encrypted. Mail whose body is not stored here (see [Download options](#download-options-and-storage)) is skipped and reported, not downloaded; so is a message above 256 MiB (see [Large mail](#large-mail)).
- **Save as .eml** in the reader's toolbar saves the open message as it is stored. **View source** next to it shows the stored message (header fields and body) as text to read or copy, up to its first 2 MiB.
- **Export settings…** and **Import settings…** in Settings → Accounts move your setup to another computer. The file holds accounts, identities, signatures and preferences, but no passwords, no rules and no security settings (keys, certificates, Autocrypt, DKIM). Importing shows what would change first. A new account asks for its password through the usual dialog and starts with default security settings; an existing one keeps its passwords and security settings. A server or user name that differs from the existing account, an insecure connection or a switch between IMAP and POP3 is refused. A new account whose servers are outside its address's domain is not pre-selected.

![The summary after importing an mbox file into a folder](screenshots/import-export-light.png)

## Download options and storage

By default Hermod downloads every message of an IMAP account whole. Settings → Storage changes that per account, and per folder:

![Settings → Storage](screenshots/settings-storage-light.png)

- **Sync** turns a folder off. It stays in the list, greyed; opening it fetches it once. The INBOX is always synced and Drafts always whole.
- **Download:** *Whole messages* or *Headers only*. A message stored by its header only shows in the list and is found by subject and sender; its body is fetched when you open it (the reader says so while offline).
- **Whole if younger than** and **Whole if smaller than** keep the bodies of recent or small mail and leave the rest as headers.
- A folder can have its own choice (*As the account* by default). The change applies from the next sync; if you allow more, the missing bodies come in newest first. If you allow less, what is stored stays until you free it.

Mail kept by its header cannot be searched by its text, so **On the server** in the search box asks the server. POP3 accounts have no such options: their mail lives only here.

The **Space on this computer** list shows what each account's mail takes. **Compact database** (Settings → Storage → Database) rebuilds the index file to give back the space deleted mail left in it, for example after removing an account; it needs free disk space about the size of the index and can take a minute on a large store. **Free space** drops the bodies of old or large mail that the server still has (choose *Older than* and *Or larger than*; *Show what it frees* first). The mail stays in the list and its body comes back when you open it. It never drops drafts, unsent or queued mail, POP3 and local mail, or bodies under 8 KB.

## Keyboard shortcuts

Press `?` in the main window, or choose Help → Keyboard shortcuts, for the list.

| Keys | Action |
|---|---|
| `J` / `↓`, `K` / `↑` | Next, previous message |
| `⇧J`, `⇧K` | Extend the selection |
| `⌘A` (Ctrl+A) | Select all messages in the list, or the text of the open message |
| `Esc` | Clear the selection; close Calendar, Contacts or Settings |
| `E` | Archive |
| `!` | Junk, or not junk in Junk |
| `⌫` | Delete |
| `V` | Move to a folder |
| `S` | Flag or remove the flag |
| `U` | Mark as unread or read |
| `C` | New message |
| `⌘↩` (Ctrl+Enter) | Send (in the compose window) |
| `R`, `⇧R`, `F` | Reply, reply all, forward |
| `/`, `⌘F`, `⌘K` (Ctrl+F, Ctrl+K) | Search (`↓` from the box: the first hit) |
| `⌘1` (Ctrl+1) | Mail |
| `⌘2` (Ctrl+2) | Calendar |
| `⌘3` (Ctrl+3) | Contacts |
| `N` | New event or contact (in Calendar or Contacts) |
| `L`, `W`, `M`, `T` | In Calendar: list, week and month view, today (`J`/`K` or the arrows move on) |
| `⌘P` (Ctrl+P) | Print the open message |
| `⌘O` (Ctrl+O) | Open the message in a window of its own (or double-click it) |
| `⇧F10`, context-menu key | The menu of the focused message or folder |
| `⌘,` (Ctrl+,) | Settings |
| `?` | The shortcut list |

## Notifications and the unread badge

Hermod shows a desktop notification for new mail in an INBOX, from IDLE, a sync or a POP3 poll: sender and subject only, never body text. More than three new messages within a few seconds become one "N new messages". The first sync of an account, mail you already read, older mail moved into an INBOX and Hermod's own sent mail and drafts are never announced. Clicking a notification brings Hermod to the front; it does not open the message.

Reminders of calendar events (their display and sound alarms, also those of other programs) are shown as notifications while Hermod runs: the event's title, then its time and location. A reminder missed while Hermod was closed or the computer slept comes later, until the event starts; reminders of events you declined, cancelled events and unanswered invitations do not come. Several at once become one "N event reminders", and at most one reminder notification comes per minute. Event reminders are switched off in Settings → General.

The Dock icon (macOS) or the launcher (Linux desktops with a badge API) shows the unread count of all INBOXes, Windows a red dot on the taskbar icon. Notifications are switched off in Settings → General.

## Opening `mailto:` links

Hermod handles `mailto:` links (RFC 6068: to, cc, bcc, subject, body, in-reply-to; attachments, `from` and other headers are ignored) by opening a prefilled compose window; a second launch hands its link to the running instance. To make Hermod the default mail app, use the intro or Settings → General → Desktop integration:

- macOS: **Set as default** beside Mail links (needs the app bundle, in your Applications folder).
- Windows: **Install** adds Hermod to the Start menu, then **Open Windows settings…** leads to the page where you choose Hermod for MAILTO.
- Linux: **Install** adds Hermod to the app menu, then **Set as default**.

## Settings

Settings (`⌘,` or the gear in the sidebar footer; `Esc`, the gear again or choosing a folder, Calendar or Contacts closes it) has the sections General, Accounts, Identities, Signatures, Rules, Security, Storage and Remote images. Every change applies at once. Everything can be edited here; it is stored in the accounts file, which you can also edit by hand. The [Settings reference](Settings) lists every key.
