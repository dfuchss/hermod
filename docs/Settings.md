# Settings and the accounts file

Everything Hermod keeps about accounts and preferences is in one TOML file, `accounts.toml`; passwords are not in it but in the [system keychain](Privacy-and-Security.md#where-your-data-lives). The Settings view changes every key except the account ids, the protocol of an account (IMAP or POP3) and the two test-only keys marked below, and applies changes at once. You can also edit the file by hand while Hermod is not running. Hermod writes it atomically and readable by you only (mode `0600`).

| Platform | File |
|---|---|
| macOS | `~/Library/Application Support/org.fuchss.hermod/accounts.toml` |
| Linux | `~/.config/org.fuchss.hermod/accounts.toml` (or under `$XDG_CONFIG_HOME`) |
| Windows | `%APPDATA%\org.fuchss.hermod\accounts.toml` |

The environment variable `HERMOD_CONFIG` names another file, `HERMOD_DATA_DIR` another [data directory](Privacy-and-Security.md#where-your-data-lives); the command-line client has flags of the same names.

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
signature = "Ada Lovelace · Example Org"
default = true

[undo]
seconds = 10
```

## Mail accounts: `[[account]]`

| Key | Type, default | Meaning |
|---|---|---|
| `id` | string, required | Short name of the account, shown in the sidebar. Unique among mail and DAV accounts; it names the account's keychain entry. Never changes. |

Each account has exactly one of `[account.imap]` and `[account.pop3]`.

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
| `autocrypt` | `"off"`, `"on"`, `"mutual"`; `"on"` | [Autocrypt](Encryption.md#autocrypt). |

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
| `id` | string, required | As for mail accounts; shares their id space. |
| `url` | `https://` URL | The server, the DAV root (e.g. `https://cloud.example.org/remote.php/dav`) or a home set. |
| `username` | string | Login name (HTTP Basic; for Nextcloud with an app password). |
| `contacts` | bool, `true` | Sync the address books. |
| `calendars` | bool, `true` | Sync the calendars. |
| `insecure_plain_loopback` | bool, `false` | Test only: also plain `http://` to this computer, for the local test servers. Set only in the file; the app marks such accounts. |

## Identities: `[[identity]]`

Sender addresses of an account (aliases), edited in Settings → Identities & signatures. Once an account has identities, they replace its `sender` as the choices in the compose window; without any, the sender is the only identity.

| Key | Type, default | Meaning |
|---|---|---|
| `account` | account id | The account that sends for this identity. |
| `name` | string, unset | Display name. |
| `email` | string | The From address. |
| `signature` | Markdown, unset | Inserted under `-- ` in new mail, replies and forwards. |
| `default` | bool, `false` | Used for new mail. A reply uses the identity the original was sent to. |

## Preferences

| Table and key | Type, default | Settings | Meaning |
|---|---|---|---|
| `[notifications] enabled` | bool, `true` | General → Notifications | Desktop notifications for new mail in an INBOX. |
| `[undo] seconds` | integer, `10` | General → Undo window | How long moves, deletes and sent mail wait before they reach the server; `0` sends at once and leaves nothing to undo. |
| `[reading] mark_read_seconds` | integer, `0` | General → Mark as read | Seconds an opened message stays unread; `0` marks it read when opened. |
| `[appearance] density` | `"comfortable"`, `"compact"`; `"comfortable"` | General → Density | Row height of the message list. |
| `[compose] signature_position` | `"below-quote"`, `"above-quote"`; `"below-quote"` | General → Signature in replies | Where the signature goes in a reply or forward. |
| `[discovery] provider_database` | bool, `true` | Accounts → Look up settings in Thunderbird's provider database | Ask Mozilla's ISPDB when the domain publishes no settings. Mozilla learns the domain, never the address. |

## Stored elsewhere

Some choices live in the [store](Privacy-and-Security.md#where-your-data-lives), not in the file: *Show HTML* and the per-sender Text/HTML choice, the remote-image sender list (and whether images may also load over plain `http`), the pinned recipient keys and the Autocrypt keys of other people.
