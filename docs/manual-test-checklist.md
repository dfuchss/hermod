# Hermod manual test checklist

Click-through checks that the automated tests cannot prove (webview, CSP, OS integration, real
servers). Tick an item only after seeing the expected result. Items marked **[DOCKER]** need the
local test servers below (a normal build against real Dovecot, Postfix, Nextcloud and Radicale);
items marked **[REAL]** need the outside world (other mail clients, real DNS, the system
pinentry); everything else works in the demo.

## Setup

Demo (throwaway data dir `$TMPDIR/hermod-demo`, mock keyring, fake IMAP/POP3/SMTP/DAV, sending "succeeds" without leaving the process):

1. `export PATH=/opt/homebrew/opt/rustup/bin:$PATH`
2. `cargo build -p hermod --features demo`
3. In `app/ui`: `trunk serve`
4. Start `HERMOD_DEMO=1 HERMOD_DEMO_VIEW=<view> target/debug/hermod` (a demo build refuses to start without `HERMOD_DEMO=1`).

`HERMOD_DEMO_VIEW` values: `inbox` (default), `reader`, `html`, `compose`, `compose-encrypted`,
`key-changed`, `add-account`, `add-pop3`, `pop3`, `welcome`, `outbox`, `signed`, `unverified`,
`tampered`, `encrypted`, `locked` (passphrase `hermod-demo`), `calendar`, `list`, `week`, `month`, `invitation`,
`bulk`, `undo`, `shortcuts`. Optional: `HERMOD_DEMO_THEME=dark`, `HERMOD_DEMO_WINDOW_POSITION=x,y`.
Signed/encrypted demo mail needs `gpg` on PATH. S/MIME needs GnuPG >= 2.4 (`gpgsm`).

### Local test servers ([DOCKER])

Real servers in Docker (colima) with fictional, seeded accounts instead of real ones. They listen
on 127.0.0.1 only, and Hermod reaches them without TLS through the account setting
`security = "insecure-plain-loopback"` (loopback addresses only, set only in the accounts file;
the app shows a red "Insecure local test connection" notice and a "NO TLS" tag).

1. `colima start --cpu 3 --memory 3 --disk 20 --vm-type vz` (first time: pulls ~3.2 GB of images)
2. `scripts/dev-servers.sh start`: creates and seeds the servers once (about a minute); later runs only start them.
3. Quit any running Hermod (single instance), then `scripts/dev-app.sh`: writes `~/.hermod-dev/app` (accounts file, data dir, GnuPG home), puts the fictional passwords into the macOS keychain (`org.fuchss.hermod.secrets`, one entry), builds `hermod` (debug), runs `trunk serve` and starts the app. `scripts/dev-app.sh --setup` only sets up and syncs every account once with the engine.
4. Done: quit the app, `scripts/dev-servers.sh stop`, `colima stop`. Clean up with `scripts/dev-app.sh --clean` (app dir and keychain entry) and `scripts/dev-servers.sh reset` (fresh servers) or `rm -rf ~/.hermod-dev`.

| Account | What | Notes |
|---|---|---|
| `dev-alice` | IMAP + SMTP, alice@example.test | the seeded mail: attachments, newsletter, PGP, S/MIME, invitations, Autocrypt, DKIM, drafts of other clients, 1500 fillers in `Bulk` |
| `dev-bob` | IMAP + SMTP, bob@example.test | organizer of the invitations; send from here to alice |
| `dev-carol` | POP3 + SMTP, carol@example.test | four mails delivered by Postfix |
| `dev-dave` | IMAP, dave@example.test | wrong password in the keychain on purpose; the right one is `Fictional-Dave-Pass-4` |
| `dev-cloud` | Nextcloud (contacts, calendars Personal and Work) | web UI http://127.0.0.1:10080, alice / `Fictional-Cloud-Pass-34` |
| `dev-radicale` | Radicale (calendar Radicale) | calendars only |

Helpers: `scripts/dev-servers.sh send <user> [subject]` (Bob mails a user through Postfix),
`event [summary]` (another client adds an event to alice's Personal calendar),
`contact <name> <address>` (another client stores a contact; `bob@example.test` edits Bob),
`doveadm <args>` (look at the server, e.g. `doveadm search -u alice@example.test mailbox Archive all`),
`status`, `reset`. Ports: IMAP 10143 (TLS 10993), POP3 10110 (TLS 10995), submission 10587
(TLS 10465), Nextcloud 10080, Radicale 10232. The TLS ports present a certificate from an
untrusted throwaway CA. Any other build (e.g. the bundle) runs against them after
`eval "$(scripts/dev-app.sh --env)"`.

---

## 1. Start-up and security shell

- [ ] **[DOCKER]** Bundled release build: `cargo tauri build`, then `eval "$(scripts/dev-app.sh --env)"` and start the binary in `target/release/bundle/macos/Hermod.app/Contents/MacOS/`. Expected: UI loads under the strict CSP, is fully styled (fonts, colours, layout), no blank window; no CSP violations in the webview console; the dev accounts sync.
- [ ] Start a demo build without `HERMOD_DEMO=1`. Expected: it refuses to start.
- [ ] `HERMOD_DEMO_VIEW=welcome`. Expected: no accounts, welcome screen offers adding an account and importing settings; an import that adds an account leaves the welcome screen for the mail.
- [ ] `HERMOD_DEMO_VIEW=inbox`. Expected: folder tree, message list and an empty reader pane; demo accounts visible.
- [ ] `HERMOD_DEMO_THEME=dark` and `light`. Expected: both themes readable, no unstyled elements.
- [ ] Connection dots in the sidebar: watch them while the demo syncs. Expected: each account shows a status dot that changes between connecting/connected states, tooltip names the state.
- [ ] **[DOCKER]** Take the servers away: `scripts/dev-servers.sh stop` while the app runs. Expected: dots turn to offline/error, cached mail stays readable; `scripts/dev-servers.sh start` restores the dots without restart.
- [ ] **[DOCKER]** With the dev app running, start a second one: `eval "$(scripts/dev-app.sh --env)"; target/debug/hermod`. Expected: refused (data dir lock / single instance), the first keeps running.
- [ ] `HERMOD_DEMO_VIEW=add-account`. Expected: form validates host/port/security, password field masked; Debug/log never shows the password. The password `wrong` is refused and a server under `offline.example` is unreachable: the form stays open with the reason and offers "Add without checking". Editing an account does the same with "Save without checking".
- [ ] `HERMOD_DEMO_VIEW=add-pop3`. Expected: form preset to POP3 with leave-on-server / delete-after-N-days / delete-when-deleted-here options.
- [ ] **[DOCKER]** `dev-dave` starts with a wrong password. Expected: a clear password error under it, no retry storm (`docker logs hermod-dev-mail 2>&1 | grep -c 'auth failed'` stays small); "Enter password" with `Fictional-Dave-Pass-4` syncs it, the keychain then holds it (`security find-generic-password -s org.fuchss.hermod.secrets -a "passwords:$HOME/.hermod-dev/app/accounts.toml" -w`), `~/.hermod-dev/app/accounts.toml` holds no password.
- [ ] **[DOCKER]** Add an account in the app for host `127.0.0.1`, port 10993 (TLS), user `carol@example.test`. Expected: refused with an untrusted-certificate error; the form offers no plain-text option.
- [ ] **[DOCKER]** Insecure marker: with the dev accounts, the sidebar shows the red "Insecure local test connection" notice listing all `dev-*` accounts and a "NO TLS" tag on each mail account. Edit `~/.hermod-dev/app/accounts.toml`, set one IMAP host to `example.org`, restart. Expected: that account is refused at once ("not this computer"), nothing is sent.

## 2. Reading

- [ ] Fresh start (no `mail_layout` in the accounts file). Expected: the list is above the reader, one line per message (sender, subject, date) under From/Subject/Date headers, unread rows bold, marks for attachment, reply and flag. Click, `J`/`K`, the arrow keys, Shift and Cmd/Ctrl selection, drag to a folder and search work as in the columns layout. Settings → General → Mail layout shows **List above message** chosen; **Columns** puts the list beside the reader at once, and the file then says `mail_layout = "columns"`. Light and dark both readable.
- [ ] In that layout, drag the bar between list and reader. Expected: the list follows the pointer; the list stays at least 200 px, the reader at least 200 px. Tab to the bar: it shows a focus ring and the arrow keys move it. A double click resets it. Restart: layout and height are kept. Make the window small: both panes stay usable. **Columns** brings back the three columns.
- [ ] `reader`: select a message. Expected: header (from, to, date), body as text, unread dot clears.
- [ ] `html`: open the HTML message. Expected: HTML renders in the sandboxed frame with layout intact, no scripts run.
- [ ] HTML mail with remote images (newsletter): open it. Expected: remote images blocked by default with a notice/button to load them; after allowing, they appear.
- [ ] Open a newsletter that repeats the same image several times. Expected: every instance renders, not only the first.
- [ ] Open a mail with an inline `cid:` image. Expected: shown inline.
- [ ] Open a very long thread / big body. Expected: scrolls smoothly, list stays responsive.
- [ ] **[DOCKER]** `scripts/dev-servers.sh stop`, then open a mail of `dev-alice` that was synced before. Expected: readable from the local store.
- [ ] Search for a word from a body. Expected: results appear quickly, matches highlighted/listed.
- [ ] **[DOCKER]** Search `dev-alice` for `quokka` (1500 fillers in `Bulk`). Expected: a notice says the results are capped at 1000.
- [ ] `pop3`: open the POP3 account's Inbox. Expected: messages shown from the local mailbox, no duplicates after a manual refresh.
- [ ] Authentication result of a mail (DKIM/DMARC, setting "check DKIM" on). Expected: pass/fail chip appears without delaying the reader; off in settings removes it.
- [ ] Mail with a spoofed From vs. protected headers (`signed` view, From mismatch). Expected: warning shown about the mismatch.

## 3. Attachments

- [ ] Open a mail with a PDF attachment, click Open. Expected: opens in the default viewer.
- [ ] **[DOCKER]** Open `quarterly-report.pdf` ("Quarterly report" in `dev-alice`), then run `xattr -l <opened file>` (macOS). Expected: `com.apple.quarantine` present.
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
- [ ] **[DOCKER]** Click the `mailto:` link in "Hermod Weekly" (`dev-alice`). Expected: a compose window opens with bob@example.test, subject "Newsletter reply" and body "Hello Bob" filled.
- [ ] Click a `javascript:` or `file:` link. Expected: refused / nothing happens.
- [ ] Middle-click / drag a link. Expected: the app does not navigate away from the UI.

## 5. Triage

- [ ] Press `?` (or `HERMOD_DEMO_VIEW=shortcuts`). Expected: overlay lists Move around, Act on mail, Write, Everywhere; Esc closes it.
- [ ] `j`/`k` and arrow keys. Expected: selection moves down/up, reader follows.
- [ ] With a DAV account synced: `⌘1`, `⌘2`, `⌘3` (Ctrl on Linux and Windows). Expected: Mail, Calendar, Contacts, also from Settings; nothing while a dialog is open; plain `a` and `p` do nothing.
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
- [ ] **[DOCKER]** In `dev-carol` (POP3) delete "POP3 message 1", then search for `POP3 message` (Trash is left out of a search beyond one folder) and again for `POP3 message in:trash`, select the result in Trash and delete. Expected: a confirmation dialog warns the deletion is permanent; Cancel changes nothing.
- [ ] **[DOCKER]** `scripts/dev-servers.sh stop`, archive/flag/move several `dev-alice` mails, `scripts/dev-servers.sh start`. Expected: queued actions replay in order on the server; none lost (check with `scripts/dev-servers.sh doveadm search -u alice@example.test mailbox Archive all` and `doveadm fetch -u alice@example.test 'flags hdr.subject' mailbox INBOX flagged`).
- [ ] **[DOCKER]** Bulk-archive several `dev-alice` mails, quit during the undo window, relaunch with `scripts/dev-app.sh`. Expected: the held action still replays (and undoes as a whole if Undo is used); the server shows the result.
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
- [ ] **[DOCKER]** Open "Draft from Thunderbird" and "Draft from Apple Mail" in `dev-alice` Drafts (stored with those clients' headers). Expected: they appear in the list and open in compose with their fields (To, Cc, subject, body) intact.
- [ ] **[DOCKER]** Open "Encrypted draft from Thunderbird" in `dev-alice` Drafts (only the body encrypted, to alice). Expected: opens with the fields it keeps outside the encrypted part (recipients, subject) filled and the body decrypted.
- [ ] **[DOCKER]** Delete a draft in `dev-alice`. Expected: removed on the server too (`scripts/dev-servers.sh doveadm search -u alice@example.test mailbox Drafts all`).
- [ ] Send to an address while offline (demo: stop network/real). Expected: mail parked in Outbox, sent after reconnect.

## 7. Crypto (OpenPGP and S/MIME)

- [ ] `signed`: open the message. Expected: green verified chip with the signer.
- [ ] `unverified`: Expected: neutral/unknown-key chip, not shown as verified.
- [ ] `tampered`: Expected: red bad-signature badge with a clear warning.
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
- [ ] **[DOCKER]** "Hello with an Autocrypt header" from frank@example.test (`dev-alice`; Autocrypt Level 1 header with `prefer-encrypt=mutual`), then compose to frank. Expected: key suggested in compose for that peer, not silently used until accepted/pinned.
- [ ] **[DOCKER]** "Signed with OpenPGP" and "Encrypted with OpenPGP" from Bob (`dev-alice`, made by plain gpg, not by Hermod). Expected: verified chip with Bob as signer; the encrypted one is not decrypted until Decrypt, then shows the text (room code 4711) and the signature. Reply encrypted to Bob, then open it in `dev-bob`. Expected: sent encrypted (Bob's key is in the dev GnuPG home).
- [ ] **[DOCKER]** S/MIME mail made by OpenSSL (fictional test PKI of `crates/gpg/tests/fixtures/smime`): "S/MIME test: alice-signed" in `dev-alice` verifies (the dev GnuPG home trusts the test root), "S/MIME test: untrusted-ca" does not. Expected: distinct S/MIME badges, no trust question pops up.
- [ ] **[DOCKER]** "Sent through Postfix (DKIM-signed)" in `dev-alice` carries a DKIM signature of example.test, whose key is in no DNS. With "check DKIM" on, expected: the DKIM chip says the signature could not be checked or failed, never "pass"; the reader is not delayed.
- [ ] **[REAL]** DKIM/DMARC of mail from a real domain (real DNS). Expected: pass chip for a correctly signed mail, fail for a broken one.
- [ ] **[REAL]** PGP interop with Thunderbird/Mutt (sign, encrypt, decrypt both ways). Expected: all combinations work.
- [ ] **[REAL]** Real pinentry: decrypt with a passphrase-protected key. Expected: pinentry appears and works. (The dev GnuPG home never shows a pinentry, by design.)
- [ ] Compose with S/MIME and PGP both possible. Expected: scheme auto-choice, or Ask prompts for it.
- [ ] Reply to an encrypted mail. Expected: the decrypted subject is kept; quote does not leak into an unencrypted copy unexpectedly.

## 8. Contacts

- [ ] Open the add-contacts (DAV) dialog (`add-account` view, DAV form). Expected: URL, username, password; switches for contacts and calendars.
- [ ] Demo DAV account: compose To field typing a name. Expected: demo people complete addresses.
- [ ] **[DOCKER]** `dev-cloud` (Nextcloud) and `dev-radicale`: contacts and calendars sync. Edit a contact on the server: `scripts/dev-servers.sh contact "Bob Renamed" bob@example.test`. Expected: syncs incrementally; the edited contact shows up after the next sync. (Adding such an account in the app needs `https://`; the plain local servers can only come from the accounts file.)
- [ ] Search contacts by partial name/email. Expected: matches by full-text; odd characters do not break it.
- [ ] **[DOCKER]** Add or edit a contact of `dev-cloud` (when the UI offers it). Expected: change appears on the server (Nextcloud web UI http://127.0.0.1:10080, or `curl -u alice:Fictional-Cloud-Pass-34 http://127.0.0.1:10080/remote.php/dav/addressbooks/users/alice/contacts/<uid>.vcf`).

- [ ] Contacts → pick a contact → **Move to…** (folder icon next to Edit). Expected: a dialog lists the other writable address books by account (not the read-only directory, not the contact's own); arrow keys, Home, End and Enter work, Escape closes; long names end in "…" with the full name as a hint; the contact then shows in the chosen address book. A read-only contact has the button disabled.
- [ ] **[DOCKER]** Move a contact from `dev-cloud` to `dev-radicale` (two DAV accounts), first with `dev-radicale` stopped. Expected: the contact shows in the target at once; the original stays on Nextcloud until Radicale has the copy, then it is deleted there; the vCard keeps its UID.
- [ ] **[DOCKER]** With `dev-radicale` stopped, move a contact from `dev-cloud` to it, then Settings → edit `dev-cloud` → clear **Sync address books** → Save. Expected: Hermod refuses and offers **Switch off and discard the waiting changes**; choosing it switches off; once Radicale runs again the copy is there and the original is still on Nextcloud.

## 9. Calendar

- [ ] `calendar`: the calendar opens in the week view (the default). Expected: the current week as a time grid. `list`: agenda list. Expected: upcoming events grouped by day.
- [ ] Agenda colours: Expected: each calendar's colour shows on its events.
- [ ] `week`: week view. Expected: events placed on correct day/time, all-day and recurring events included, navigation between weeks works.
- [ ] `month`: month view. Expected: the month's weeks from Monday, neighbouring days dimmed, today marked; events as chips with their time (all-day ones without) in their calendar's colour; a crowded day ends in "+N more", which (like the day number) opens that day in the week view; clicking an event opens it, clicking a free spot of a day starts a new event at 09:00; `J`/`K` change the month. Settings → General → Calendar view makes the calendar open in List, Week (default) or Month.
- [ ] **[DOCKER]** Events arrive: `scripts/dev-servers.sh event "Added on the server"` (tomorrow 11:00 UTC, Personal). Expected: appears in the agenda after sync. The seeded calendars show recurring events (weekly Yoga, daily stand-up with one day skipped, monthly planning, weekly climbing on Radicale) and all-day ones.
- [ ] `invitation`: open the invitation mail. Expected: invitation card with title, time, organizer and Accept / Tentative / Decline buttons.
- [ ] Click Accept. Expected: card shows the answered state; a REPLY is queued/sent and the event is stored with the new status.
- [ ] Click Decline, then change to Accept. Expected: status updates each time.
- [ ] Open a cancellation mail. Expected: event removed or marked cancelled in the agenda.
- [ ] **[DOCKER]** Accept "Invitation: Design review" (and the recurring "Weekly sync") from Bob in `dev-alice`. Expected: `dev-bob` receives the REPLY; the event is created on Nextcloud (`curl -s -u alice:Fictional-Cloud-Pass-34 -X PROPFIND -H 'Depth: 1' http://127.0.0.1:10080/remote.php/dav/calendars/alice/personal/`). "Cancelled: Team lunch" removes or marks cancelled the team lunch in alice's calendar.

- [ ] Open an own event without attendees → **Move to…**. Expected: the other writable calendars by account; a repeating event says all its events move; after the move the event shows in the chosen calendar's colour. Invitations and events with attendees offer no move (they open locked).
- [ ] **[DOCKER]** Move a repeating event from `dev-cloud` Personal to Work, and to `dev-radicale`. Expected: the whole series (with its exceptions) is in the target with the same UID; the original is gone from the source only after the copy is there.

## 10. Notifications

- [ ] **[DOCKER]** Put the window in the background, `scripts/dev-servers.sh send alice`. Expected: an OS notification with sender and subject.
- [ ] **[DOCKER]** Dock badge (dev accounts). Expected: shows the unread count, updates when reading, clears at zero.
- [ ] **[DOCKER]** Click the notification of a `send alice` mail. Expected: the app focuses on that mail.
- [ ] **[DOCKER]** Disable notifications in the OS/app, `scripts/dev-servers.sh send alice`. Expected: none shown, badge unaffected as set.

## 11. Settings

- [ ] Open Settings. Expected: sections for accounts, folders, search, security options (e.g. check DKIM, remote images, revocation) as implemented.
- [ ] Toggle the DKIM check, reopen a mail. Expected: behaviour follows the setting.
- [ ] Remote images setting: always load vs. ask. Expected: reader follows it.
- [ ] Folder setup: change Sent/Drafts/Trash/Archive mapping. Expected: later actions use the chosen folders.
- [ ] Edit an account (host, password). Expected: saved, reconnect uses the new values.
- [ ] Remove an account. Expected: confirmation; its mail disappears from the UI; its password is gone from the keychain entry.
- [ ] Settings changed, restart the app. Expected: persisted.
- [ ] **[DOCKER]** Settings → Storage → Location: *Show in Finder* opens the data folder. *Move…* into a new, empty folder on another drive (a USB stick or a disk image). Expected: the dialog names the folder, the space needed and the free space; *Move* shows progress, then Hermod restarts; Location shows the new folder, all mail, drafts and local folders are there, and *Old copy* names the old folder. `hermod-cli list INBOX` (app quit) lists the same mail.
- [ ] Move again into a folder with other files, into a subfolder of the data folder, and onto a full disk image. Expected: each refused with the reason; nothing changes.
- [ ] During a large move, force-quit Hermod (Activity Monitor). Expected: Hermod starts on the old folder with all mail; the target holds `.hermod-unfinished`; moving into it again works.
- [ ] *Remove old copy*. Expected: asks first, then the old folder is gone. *Reset to default location* moves the data back.
- [ ] Move to B, receive mail, then *Reset to default location* while the old copy is still in the default folder. Expected: *Replace it* and *Use it as is* are offered, *Cancel* is the default, and both last-changed times are shown. *Use it as is*: no *Old copy* row afterwards (B is not offered for removal). *Replace*: the default folder has the new mail, and B is the old copy.
- [ ] With a compose window open (a draft typed), *Move…*. Expected: the draft is saved and the window closes before the copy starts.
- [ ] Run `hermod-cli --data-dir B sync` while choosing B (a Hermod folder) in *Move…*. Expected: *Replace it* and *Use it as is* are refused; B is unchanged.
- [ ] During a move, open a `mailto:` link. Expected: a message says Hermod is moving its data; no compose window opens.
- [ ] Eject the drive with the data folder, start Hermod. Expected: refused with "is its drive connected?"; it starts again once the drive is back (or after deleting `storage.toml`).
- [ ] Release build outside a Cargo target folder, Settings → General → Desktop integration. Linux and Windows: **Install**, start Hermod from the menu (its icon and window belong together), then make it the default for mail links (Windows: in the settings page that opens) and click a `mailto:` link in a browser. Expected: a compose window opens; back in Hermod the row says so. Move the program file and start it: **Update** is offered. **Uninstall** removes the entry.
- [ ] macOS: with the bundle in Applications, **Set as default** beside Mail links, then click a `mailto:` link. Expected: a compose window opens and the row says so.
- [ ] The same steps in the intro (fresh start, second step).

## 12. Quit

- [ ] Cmd+Q (macOS): check the app menu. Expected: the Quit item is labelled "Quit Hermod" (correct name, not a generic/placeholder one).
- [ ] Open two compose windows with unsaved text, Cmd+Q. Expected: both drafts are saved, then the app quits; relaunch shows both drafts.
- [ ] With encryption on and no own key, two unsaved compose windows, Cmd+Q. Expected: quit is stopped with an explanation; nothing is lost.
- [ ] Cmd+Q with a pending outgoing/held action. Expected: nothing is dropped; it is replayed after restart.
- [ ] Close the main window (red dot). Expected: behaviour as designed (app stays/quits) and compose windows are not orphaned.
- [ ] After quit, check `$TMPDIR` for the opened-attachments folder and (in demo) the throwaway data dir. Expected: attachments folder gone.
