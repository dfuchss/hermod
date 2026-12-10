# Hermod manual test checklist

Click-through checks that the automated tests cannot prove (webview, CSP, OS integration, real
servers). Tick an item only after seeing the expected result. Items marked **[REAL]** need a real
account, real server or real OS integration; everything else works in the demo.

## Setup

Demo (throwaway data dir `$TMPDIR/hermod-demo`, mock keyring, fake IMAP/POP3/SMTP/DAV, sending "succeeds" without leaving the process):

1. `export PATH=/opt/homebrew/opt/rustup/bin:$PATH`
2. `cargo build -p hermod --features demo`
3. In `app/ui`: `trunk serve`
4. Start `HERMOD_DEMO=1 HERMOD_DEMO_VIEW=<view> target/debug/hermod` (a demo build refuses to start without `HERMOD_DEMO=1`).

`HERMOD_DEMO_VIEW` values: `inbox` (default), `reader`, `html`, `compose`, `compose-encrypted`,
`key-changed`, `add-account`, `add-pop3`, `pop3`, `welcome`, `outbox`, `signed`, `unverified`,
`tampered`, `encrypted`, `locked` (passphrase `hermod-demo`), `calendar`, `week`, `invitation`,
`bulk`, `undo`, `shortcuts`. Optional: `HERMOD_DEMO_THEME=dark`, `HERMOD_DEMO_WINDOW_POSITION=x,y`.
Signed/encrypted demo mail needs `gpg` on PATH. S/MIME needs GnuPG >= 2.4 (`gpgsm`).

Real account: a normal (non-demo) build, e.g. `cargo tauri build` for the bundled release check; use a scratch mailbox, not the main one.

---

## 1. Start-up and security shell

- [ ] **[REAL]** Bundled release build: build and open the `.app`. Expected: UI loads under the strict CSP, is fully styled (fonts, colours, layout), no blank window; no CSP violations in the webview console.
- [ ] Start a demo build without `HERMOD_DEMO=1`. Expected: it refuses to start.
- [ ] `HERMOD_DEMO_VIEW=welcome`. Expected: no accounts, welcome screen offers adding an account.
- [ ] `HERMOD_DEMO_VIEW=inbox`. Expected: folder tree, message list and an empty reader pane; demo accounts visible.
- [ ] `HERMOD_DEMO_THEME=dark` and `light`. Expected: both themes readable, no unstyled elements.
- [ ] Connection dots in the sidebar: watch them while the demo syncs. Expected: each account shows a status dot that changes between connecting/connected states, tooltip names the state.
- [ ] **[REAL]** Disconnect the network with a real account. Expected: dot turns to offline/error, cached mail stays readable; reconnect restores the dot without restart.
- [ ] **[REAL]** Start a second instance on the same data dir. Expected: refused (data dir lock).
- [ ] `HERMOD_DEMO_VIEW=add-account`. Expected: form validates host/port/security, password field masked; Debug/log never shows the password.
- [ ] `HERMOD_DEMO_VIEW=add-pop3`. Expected: form preset to POP3 with leave-on-server / delete-after-N-days / delete-when-deleted-here options.
- [ ] **[REAL]** Add an IMAP account with a wrong password. Expected: clear error, no retry storm; correct password stores in the OS keychain (not in `accounts.toml`).

## 2. Reading

- [ ] `reader`: select a message. Expected: header (from, to, date), body as text, unread dot clears.
- [ ] `html`: open the HTML message. Expected: HTML renders in the sandboxed frame with layout intact, no scripts run.
- [ ] HTML mail with remote images (newsletter): open it. Expected: remote images blocked by default with a notice/button to load them; after allowing, they appear.
- [ ] Open a newsletter that repeats the same image several times. Expected: every instance renders, not only the first.
- [ ] Open a mail with an inline `cid:` image. Expected: shown inline.
- [ ] Open a very long thread / big body. Expected: scrolls smoothly, list stays responsive.
- [ ] **[REAL]** Open a mail while offline that was synced before. Expected: readable from the local store.
- [ ] Search for a word from a body. Expected: results appear quickly, matches highlighted/listed.
- [ ] **[REAL]** Search a mailbox with more than 1000 hits. Expected: a notice says the results are capped at 1000.
- [ ] `pop3`: open the POP3 account's Inbox. Expected: messages shown from the local mailbox, no duplicates after a manual refresh.
- [ ] Authentication result of a mail (DKIM/DMARC, setting "check DKIM" on). Expected: pass/fail chip appears without delaying the reader; off in settings removes it.
- [ ] Mail with a spoofed From vs. protected headers (`signed` view, From mismatch). Expected: warning shown about the mismatch.

## 3. Attachments

- [ ] Open a mail with a PDF attachment, click Open. Expected: opens in the default viewer.
- [ ] **[REAL]** After opening the PDF, run `xattr -l <opened file>` (macOS). Expected: `com.apple.quarantine` present.
- [ ] Attachment named `.html`: Expected: only Save is offered, no Open.
- [ ] Attachment named `.zip`: Expected: only Save is offered.
- [ ] Other executable-like types (`.app`, `.command`, `.dmg`). Expected: Save only.
- [ ] Save an attachment. Expected: native save dialog, file written with the right name and content.
- [ ] Open several attachments, then Cmd+Q. Expected: the opened-attachments temp folder is gone after the app quits.
- [ ] Attachment with a hostile name (`../x`, very long, control characters). Expected: name sanitised, saved inside chosen folder only.
- [ ] Compose: add an attachment, remove it again. Expected: list updates, size shown.

## 4. Links

- [ ] Click an `https://` link in a mail (`html` view). Expected: a dialog shows the real host (and full URL), with Open and Cancel; nothing opens until confirmed.
- [ ] Link whose text shows one host but points to another. Expected: dialog shows the actual target host prominently.
- [ ] Confirm Open. Expected: opens in the default browser, not inside the app.
- [ ] **[REAL]** Click a `mailto:` link. Expected: a compose window opens with the recipient (and subject/body if given) filled.
- [ ] Click a `javascript:` or `file:` link. Expected: refused / nothing happens.
- [ ] Middle-click / drag a link. Expected: the app does not navigate away from the UI.

## 5. Triage

- [ ] Press `?` (or `HERMOD_DEMO_VIEW=shortcuts`). Expected: overlay lists Move around, Act on mail, Write, Everywhere; Esc closes it.
- [ ] `j`/`k` and arrow keys. Expected: selection moves down/up, reader follows.
- [ ] `e` archives, `!` junks (unjunks in Junk), Delete/Backspace deletes, `v` opens move-to-mailbox, `s` flags, `u` toggles read. Expected: each acts on the selected mail and the list advances.
- [ ] Press Escape with a selection, then `j`. Expected: selection clears; `j` continues from the same row, not from the top.
- [ ] Turn Caps Lock on, press `r`. Expected: plain reply (not reply-all); `Shift+R` replies all with Caps Lock off.
- [ ] `f` forwards, `c` composes new, `/` focuses search.
- [ ] Shift+J / Shift+K and Cmd+A. Expected: extend selection / select all.
- [ ] `bulk` view. Expected: three messages selected, bulk bar shows the count and archive/delete/junk/flag/move buttons.
- [ ] Use a bulk-bar action. Expected: all selected mail moves; toast with Undo appears.
- [ ] `undo` view: click Undo in the toast. Expected: the archived message returns to the Inbox.
- [ ] Archive, then wait until the toast disappears. Expected: action stays done; no stale Undo.
- [ ] Undo after sending a message (compose, send). Expected: an undo-send toast during the hold window; Undo reopens the draft and nothing is sent.
- [ ] **[REAL]** Delete mail in Search results that includes POP3 Trash mail. Expected: a confirmation dialog warns the deletion is permanent; Cancel changes nothing.
- [ ] **[REAL]** Go offline, archive/flag/move several mails, reconnect. Expected: queued actions replay in order on the server; none lost.
- [ ] **[REAL]** Quit with a held bulk action, relaunch. Expected: the held action still replays (and undoes as a whole if Undo is used).
- [ ] `outbox` view. Expected: failed mail is listed with the SMTP error, offering retry, edit and discard.
- [ ] In `outbox`, edit the failed mail. Expected: the failed-mail banner hides while it is being edited and returns if the edit is abandoned.
- [ ] Retry a failed mail whose server now accepts it. Expected: mail is sent, copy in Sent, banner gone.

## 6. Compose and drafts

- [ ] `compose`. Expected: compose window opens as its own window with To/Cc/Bcc, subject, Markdown body.
- [ ] Type in To. Expected: recipient completion offers demo contacts (CardDAV), selects with Enter/Tab; quoted display names work.
- [ ] Markdown formatting (bold, list, link) then send. Expected: recipient sees multipart with text and HTML parts rendering the formatting.
- [ ] Send with Ctrl+Enter. Expected: sends, window closes, mail appears in Sent.
- [ ] Reply, Reply all, Forward from the reader. Expected: recipients, subject prefix and quote are right; Reply all does not include yourself.
- [ ] Open two compose windows, close one. Expected: only that window closes; the other keeps its text.
- [ ] Write text, wait. Expected: the draft is saved automatically to Drafts; the indicator says saved.
- [ ] Close a compose window with unsaved changes. Expected: draft saved (or discard prompt), no silent loss.
- [ ] **[REAL]** Open another client's draft (Thunderbird/Apple Mail) from Drafts. Expected: it appears in the list and opens in compose with its fields intact.
- [ ] **[REAL]** Open another client's encrypted draft. Expected: opens with the fields it keeps outside the encrypted part (recipients, subject) filled.
- [ ] **[REAL]** Delete a draft in Hermod. Expected: removed on the server too.
- [ ] Send to an address while offline (demo: stop network/real). Expected: mail parked in Outbox, sent after reconnect.

## 7. Crypto (OpenPGP and S/MIME)

- [ ] `signed`: open the message. Expected: green verified chip with the signer.
- [ ] `unverified`: Expected: neutral/unknown-key chip, not shown as verified.
- [ ] `tampered`: Expected: red bad-signature chip with a clear warning.
- [ ] `encrypted`: Expected: body not decrypted automatically; a "Decrypt" action is offered.
- [ ] `locked`: click Decrypt. Expected: passphrase prompt (passphrase `hermod-demo`); wrong one gives an error and can retry; correct one shows the body and decrypted chip.
- [ ] `compose-encrypted`. Expected: encryption on, "Saved encrypted" indicator appears after a draft save.
- [ ] Close and resume a sealed draft. Expected: a passphrase prompt before the text is shown.
- [ ] `key-changed`. Expected: blocking dialog about the changed key; sending is refused until the key is explicitly re-pinned or removed.
- [ ] Encrypt to a recipient with an ambiguous key set. Expected: blocked until one is chosen.
- [ ] Bcc recipients on an encrypted mail. Expected: hidden from others (separate copies), still delivered.
- [ ] S/MIME verdict badge on a signed S/MIME mail. Expected: verified/unverified/invalid distinct from PGP badges, labelled S/MIME.
- [ ] **[REAL]** Send a signed S/MIME mail to Thunderbird/Outlook. Expected: signature verifies there.
- [ ] **[REAL]** Receive an S/MIME mail from Outlook/Thunderbird. Expected: verifies and decrypts in Hermod.
- [ ] **[REAL]** Receive a mail from Thunderbird/Delta Chat with an Autocrypt header. Expected: key suggested in compose for that peer, not silently used until accepted/pinned.
- [ ] **[REAL]** PGP interop with Thunderbird/Mutt (sign, encrypt, decrypt both ways). Expected: all combinations work.
- [ ] **[REAL]** Real pinentry: decrypt with a passphrase-protected key. Expected: pinentry appears and works.
- [ ] Compose with S/MIME and PGP both possible. Expected: scheme auto-choice, or Ask prompts for it.
- [ ] Reply to an encrypted mail. Expected: the decrypted subject is kept; quote does not leak into an unencrypted copy unexpectedly.

## 8. Contacts

- [ ] Open the add-contacts (DAV) dialog (`add-account` view, DAV form). Expected: URL, username, password; switches for contacts and calendars.
- [ ] Demo DAV account: compose To field typing a name. Expected: demo people complete addresses.
- [ ] **[REAL]** Add a Nextcloud or Radicale account. Expected: syncs contacts incrementally; a contact edited on the server shows up after the next sync.
- [ ] Search contacts by partial name/email. Expected: matches by full-text; odd characters do not break it.
- [ ] **[REAL]** Add or edit a contact (when the UI offers it). Expected: change appears on the server.

## 9. Calendar

- [ ] `calendar`: agenda list. Expected: upcoming events grouped by day.
- [ ] Agenda colours: Expected: each calendar's colour shows on its events.
- [ ] `week`: week view. Expected: events placed on correct day/time, all-day and recurring events included, navigation between weeks works.
- [ ] **[REAL]** Events arrive: add an event on the server (Nextcloud/Radicale). Expected: appears in the agenda after sync.
- [ ] `invitation`: open the invitation mail. Expected: invitation card with title, time, organizer and Accept / Tentative / Decline buttons.
- [ ] Click Accept. Expected: card shows the answered state; a REPLY is queued/sent and the event is stored with the new status.
- [ ] Click Decline, then change to Accept. Expected: status updates each time.
- [ ] Open a cancellation mail. Expected: event removed or marked cancelled in the agenda.
- [ ] **[REAL]** Accept an invitation from another client. Expected: organizer receives the REPLY; event is created on the CalDAV server.

## 10. Notifications

- [ ] **[REAL]** Receive a new mail while the window is in the background. Expected: an OS notification with sender and subject.
- [ ] **[REAL]** Dock badge. Expected: shows the unread count, updates when reading, clears at zero.
- [ ] **[REAL]** Click the notification. Expected: the app focuses on that mail.
- [ ] **[REAL]** Disable notifications in the OS/app. Expected: none shown, badge unaffected as set.

## 11. Settings

- [ ] Open Settings. Expected: sections for accounts, folders, search, security options (e.g. check DKIM, remote images, revocation) as implemented.
- [ ] Toggle the DKIM check, reopen a mail. Expected: behaviour follows the setting.
- [ ] Remote images setting: always load vs. ask. Expected: reader follows it.
- [ ] Folder setup: change Sent/Drafts/Trash/Archive mapping. Expected: later actions use the chosen folders.
- [ ] Edit an account (host, password). Expected: saved, reconnect uses the new values.
- [ ] Remove an account. Expected: confirmation; its mail disappears from the UI; keychain entry removed.
- [ ] Settings changed, restart the app. Expected: persisted.

## 12. Quit

- [ ] Cmd+Q (macOS): check the app menu. Expected: the Quit item is labelled "Quit Hermod" (correct name, not a generic/placeholder one).
- [ ] Open two compose windows with unsaved text, Cmd+Q. Expected: both drafts are saved, then the app quits; relaunch shows both drafts.
- [ ] With encryption on and no own key, two unsaved compose windows, Cmd+Q. Expected: quit is stopped with an explanation; nothing is lost.
- [ ] Cmd+Q with a pending outgoing/held action. Expected: nothing is dropped; it is replayed after restart.
- [ ] Close the main window (red dot). Expected: behaviour as designed (app stays/quits) and compose windows are not orphaned.
- [ ] After quit, check `$TMPDIR` for the opened-attachments folder and (in demo) the throwaway data dir. Expected: attachments folder gone.
