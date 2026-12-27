# Privacy and security

Hermod has no server of its own and no telemetry. It talks to your mail, DAV and key servers, and to the few other places listed under [Network](#what-goes-over-the-network), and only when the section says so.

## Where your data lives

| What | Where |
|---|---|
| Accounts and preferences | `accounts.toml` in the platform's config directory, see [Settings](Settings) |
| Mail, drafts, outbox, contacts, calendars | the data directory: `~/Library/Application Support/org.fuchss.hermod` (macOS), `~/.local/share/org.fuchss.hermod` (Linux), `%APPDATA%\org.fuchss.hermod` (Windows), or a folder chosen in Settings → Storage ([how](Settings#where-the-mail-data-is)) |
| Passwords | the system keychain, service `org.fuchss.hermod.secrets`, one entry for all accounts of an [accounts file](Settings) |
| Keys and certificates | your GnuPG home (`~/.gnupg` or `$GNUPGHOME`); Hermod never copies them, and never sees a passphrase (GnuPG's pinentry asks) |

The data directory holds `index.sqlite` (SQLite in WAL mode, with an FTS5 full-text index) and `blobs/`, every message as it came from the server, named by its BLAKE3 hash. The directory is readable by you only (`0700`, files `0600`), and `hermod.lock` keeps a second Hermod from opening it. A data folder you moved to a drive without Unix permissions (FAT, exFAT) is as private as the drive's mount options make it. On Windows, the platform's folder is private through your user profile; a folder you moved elsewhere keeps the permissions of the drive or of the folder above it, so choose one only you can open. The store is not encrypted; encrypted mail stays encrypted in it, and its decrypted text is never written or indexed. Deleted content is overwritten in SQLite (`secure_delete`), and when a draft becomes encrypted its earlier plaintext versions are removed at once. With an own key, every draft is stored encrypted; without one, drafts are stored in plaintext, also those of mail that is encrypted when sent.

Removing an account deletes its mail, its waiting changes and its password in the keychain.

**Keychain.** Passwords are stored in the macOS Keychain, the Windows Credential Manager or the Secret Service (GNOME Keyring, KWallet) on Linux. There is deliberately no file fallback: without a keychain, Hermod asks for the password once per session and keeps it in memory. A password you type into the prompt is stored in the keychain like one from Add account. A password the server refused is not tried again until you enter a new one.

## What goes over the network

| Connection | When |
|---|---|
| Your IMAP, POP3 and SMTP servers | Always, over TLS (implicit or STARTTLS) with the system's certificate verification. Plain connections exist only for test servers on this computer. |
| Your CardDAV/CalDAV server | Always, over HTTPS. |
| Server discovery | When you add an account: HTTPS requests to `autoconfig.<domain>` and `<domain>/.well-known/autoconfig` (with your address as a parameter, as Thunderbird does), DNS SRV and MX lookups, then, if allowed in Settings → Accounts, Thunderbird's provider database at `autoconfig.thunderbird.net` (Mozilla learns the domain, never the address), then TLS probes of the usual host names and of the domain's first two mail exchangers (a valid certificate is required; an exchanger outside your domain needs your confirmation). Redirects only over HTTPS, and never to addresses on your own computer or network. |
| DNS for DKIM and DMARC | When a message is opened, unless *Check DKIM* is off for the account; never for mail in Sent or Drafts. Your resolver learns which domains mail you. |
| Remote images | Only after *Load once*, or for a listed sender whose domain is verified. Hermod fetches them itself over HTTPS (HTTP only if you allowed it), without cookies, referrer or credentials, with a generic user agent, never from private or local addresses, at most 4 MiB per image; only PNG, JPEG, GIF and WebP are shown. Known open trackers are refused. |
| Search on the server | Only when you switch on *On the server* in the search box: the query goes to the account's IMAP server. |
| Key lookup | Only when you click *Look up on the network* for a recipient: `gpg` asks the Web Key Directory of the address's domain, then your configured keyserver. |
| Certificate revocation | Only with *Certificate revocation: online* for an account: `dirmngr` fetches CRLs from the certificate authorities. |
| Links | Your browser, after you confirmed the address. |
| Update check | Release builds only (never debug or demo builds): `api.github.com` (the latest release of `dfuchss/hermod`) shortly after the start and every six hours, unless *Check automatically* is off in About Hermod, and when you click *Check now*; a newer release's file is then downloaded from GitHub. The request carries a user agent `Hermod/<version> (updater)`, no token and nothing about your accounts. See [Releasing](Releasing). |

## Security design

- **Isolation of the UI.** The UI runs under a strict Content Security Policy (no remote scripts, styles or images; images only from the app itself or `data:`), with a frozen JavaScript prototype. Every compose window has its own Tauri capability that allows only the compose commands, so a compose page cannot read mail or open other windows. Navigation away from the app is blocked.
- **HTML mail** is cleaned with ammonia and shown in an `iframe` with an empty `sandbox` (no scripts, no forms, no navigation). Remote URLs are replaced before the HTML reaches the web view; see [remote images](Usage#reading-mail).
- **Links** open only through a confirmation that shows the full address and warns when the link text names another host. Domains with non-ASCII characters are shown in punycode.
- **Attachments** are opened with another app only for an allowlist of document, picture, media, calendar and contact types; everything else, including attached messages, is only saved. Opened or saved files get the platform's download mark (macOS quarantine, Windows `Zone.Identifier`); legacy Office formats are not opened on Linux, which has no such mark.
- **Crypto** runs in your GnuPG; Hermod decrypts only top-level encrypted messages, refuses OpenPGP without integrity protection, shows S/MIME without integrity as text only, never imports OpenPGP keys from signatures (S/MIME certificates in signed mail do go into your keybox, as `gpgsm` does it), never lets `gpgsm` ask you to trust a root certificate, and pins recipient keys. Details: [Encryption](Encryption).
- **Forged mail.** Autocrypt keys, automatic remote images and invitation changes all require a verified sender domain; `Authentication-Results` count only under your own server's authserv-id.
- **Sending** never repeats mail that may already have been delivered: when the connection breaks after the message was handed over, it is parked for your decision. Every SMTP step has a time limit.
- **Parsing** never trusts sizes from the server: IMAP commands and answers are capped (64 MiB), oversized mail is stored by its header only (marked so in the store, never by anything in the mail's text) until you download it by hand, streamed to disk, discovery XML is parsed without DTDs and with size and depth limits.
- **Very large mail** is not read into memory: above 256 MiB the reader shows only the start, and Hermod's own sender checks (DKIM, Autocrypt) are skipped for it, so no sender is verified. Treat such a message like any unchecked mail; see [Large mail](Usage#large-mail).
- **Release builds** refuse to compile with the demo mode, the UI test bridge or the test-only certificate roots, and `scripts/check.sh` checks that the app's and the CLI's dependency trees contain none of them, nor the test-only DNS overrides.
- The code forbids `unsafe` in every crate.

## Security audit

An internal audit in four rounds (December 2026) found no critical, high or medium issues remaining; the fixes cover, among others, encryption by default being enforced by the engine, the iMIP and Autocrypt sender checks, the authserv-id rule, the S/MIME text-only rule, the SMTP time limits and "may have been sent" handling, discovery's foreign-host confirmation, store permissions and the release-build guard.

Open points, accepted for now:

- On Linux with libksba older than 1.9, `gpgsm` cannot decrypt AES-GCM S/MIME mail at all.
- S/MIME mail is shown as text only, because `gpgsm` (2.5.24) does not yet produce usable AES-GCM (AuthEnvelopedData); a test notices when it does, and the restriction will then be lifted.
- Autocrypt keys are not learned from providers whose DKIM signature does not cover the Autocrypt header (for example Gmail).
- Without `authserv_id`, your server's own `Authentication-Results` are ignored; only Hermod's own DKIM/DMARC check is shown.
- *Best match* search returns one page of at most 500 hits.
- The Windows `Zone.Identifier` code for opened attachments has not been tested on Windows yet.
- When the engine refuses an account edit that came with a new password, the old password is put back only after the engine resumed, so the old server can briefly see the new one.

The audit was done by AI agents, not by an independent party. Hermod has not had an external review.
