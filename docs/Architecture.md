# Architecture

Hermod is a headless mail engine with two front ends: the desktop app (Tauri v2 with a Leptos UI) and a command-line client. All mail, DAV and crypto logic lives in the engine; the app only forwards commands and events.

| Path | What |
|---|---|
| `crates/protocol` | Types the UI sees: DTOs, commands, events, search queries, security verdicts. Serde only, compiles to wasm. |
| `crates/core` | IDs, configuration types and errors; the backend-neutral traits for contacts and calendars. |
| `crates/store` | The offline store: SQLite (rusqlite, WAL, FTS5) plus content-addressed message blobs; schema migrations and their guards. |
| `crates/imap` | IMAP behind a narrow `ImapSession` trait, implemented with async-imap over tokio-rustls. |
| `crates/pop` | An own POP3 client (RFC 1939, STLS, response codes), about 700 lines with tests; `async-pop` lacked STLS and current rustls. |
| `crates/smtp` | SMTP submission with lettre's connection; drives MAIL/RCPT/DATA itself to tell "not sent" from "may have been sent", and never re-encodes the message bytes. |
| `crates/mime` | Parsing with mail-parser (with byte offsets for signed parts), choosing what to show, sanitising HTML with ammonia, building mail with mail-builder and pulldown-cmark, PGP/MIME and S/MIME wrapping, protected headers. |
| `crates/gpg` | `gpg` and `gpgsm` discovery, a process runner and status-line parser, key resolution and verdicts; the `CryptoBackend` trait with `GpgBackend` (OpenPGP) and `GpgsmBackend` (S/MIME). |
| `crates/dav` | CardDAV and CalDAV through libdav, with calcard for vCard and iCalendar; a fake DAV server for tests. |
| `crates/engine` | The façade: account actors, sync, the op queue, outbox and drafts, search, DAV sync and editing, invitations, Autocrypt, DKIM/DMARC, remote images, server discovery, the accounts file and the keychain. |
| `crates/cli` | `hermod-cli`: the engine on the command line (accounts, sync, watch, list, show, search, contacts, calendar, S/MIME import, verify). |
| `crates/testkit` | Real servers in Docker for the integration tests, and the seeding of the local test servers. |
| `app/src-tauri` | The Tauri app: commands that call the engine, engine events forwarded to the UI, windows and their capabilities, notifications, badge, `mailto:`, links, attachments, the keychain prompt; the demo mode and the UI test bridge (features `demo` and `ui-bridge`, debug builds only). |
| `app/ui` | The UI in Leptos (client-side rendering, built with Trunk to wasm). |
| `app/ui-tests` | Click-through tests in Playwright WebKit against the demo app, and the [screenshot](Screenshots) specs. |

## Engine and actors

`Engine` owns the store and runs one actor (a tokio task) per account. An IMAP actor keeps a worker connection for syncs, fetches and replays, and when watching an IDLE connection on the INBOX; other folders are polled. A POP3 actor polls and downloads into local folders. A DAV actor syncs the address books and calendars of its account and replays their queued changes. Actors report their connection state and retry with exponential backoff and jitter. Progress and changes go out as `EngineEvent`s on a broadcast channel; the app passes them to the UI.

A sync is a step-wise job: INBOX first, newest mail first, in batches of at most 8 MiB or 200 messages, with commands served between batches so a large first sync does not block the UI. Change detection uses QRESYNC where available, else CONDSTORE plus a UID diff, else a plain UID and flag diff. A UIDVALIDITY change drops that mailbox's index entries and keeps the blobs.

## Offline changes

Every user action is applied to the store at once and recorded as a batch in the **op queue**, which names mailboxes by id (so renames are safe). Batches replay in order per account as UID-set commands (MOVE falls back to COPY and EXPUNGE; with CONDSTORE, stores use `UNCHANGEDSINCE`). A `not_before` hold implements the undo window. Flag changes merge and are never held. A message expunged on the server wins over local changes to it. Contact and event changes use the same queue, guarded by ETags; a conflict is parked for the user.

Outgoing mail sits in a durable **outbox** (queued, sending, sent, failed); mail found in the *sending* state after a crash is parked as failed instead of being sent again. **Drafts** have their own table; encrypted drafts are sealed to the own key.

## Store

- Raw RFC 822 messages as blobs named by their BLAKE3 hash, written durably; SQLite is the source of truth for flags and sync state.
- One writer and three read-only connections, so reads (lists, search, opening a message) are not blocked by a sync.
- FTS5 over subject, sender, recipients and body; search terms are always quoted, so no query can inject FTS5 syntax.
- The data directory is the platform's, `HERMOD_DATA_DIR`, or one chosen in Settings → Storage and named in `storage.toml` next to the accounts file (`crates/engine/src/relocation.rs`). A move holds the store, copies and checks it, then names the new folder atomically and restarts the app; the old copy stays until the user removes it.
- Contacts and events are stored as their raw vCard/iCalendar plus extracted fields; recurring events are expanded into an occurrences table for about a year back and two years ahead.

**Schema freeze.** The store schema was frozen at version 1 on 2026-12-11. From then on, every change is a new, append-only migration step; `schema_v1.sql` and committed steps are never edited. On opening, the store checks its SQLite `application_id`, refuses a newer schema or a foreign database, and compares its schema with what the migrations build; a mismatch stops Hermod rather than risking local mail. A data directory created before the freeze is refused and must be recreated once (mail on the server is synced again; local-only mail, drafts and outbox are lost).

## App and UI

The Tauri backend opens the engine at start, registers the commands (each also listed in `build.rs` and granted in `capabilities/`), and forwards engine events. The main window and every compose window get a navigation guard; compose windows have their own capability with only the compose commands. HTML mail is shown in a sandboxed `iframe`, links go through a custom protocol that asks before opening them. Release builds add the self-update plugin (`src/updates.rs`; see [Releasing](Releasing)); its swap helper is the app itself, started with `--hermod-apply-update`, which `run` hands over before anything else starts. The self-install plugin ([tauri-self-install](https://github.com/dfuchss/tauri-self-install), `src/self_install.rs`) adds Hermod to the menu and makes it the default for `mailto:` links, on request only; in debug builds it offers nothing and the UI shows a sample state. These two are the only plugins the main window's capability grants.

The UI is a Leptos single-page app with a virtualised message list. It talks to the backend only through Tauri's `invoke` and events, which is what the browser tests replace with a bridge to the real backend. The About dialog holds the updates section of the library's Leptos crate; debug builds show its offline status.

## Crypto

The engine never implements cryptography: it runs `gpg` or `gpgsm` with fixed options (no auto key retrieval or import, `--pinentry-mode error` for background work), reads their status lines and turns them into verdicts. Signed parts are verified against their exact bytes. Lookups on the network and Autocrypt encryption run in throwaway GnuPG homes, so nothing is imported into your keyring without your choice.
