# macOS

Hermod needs macOS 14 or later. There is no download yet; [build it](Building.md#macos) with `cargo tauri build --bundles app` and copy `Hermod.app` to `/Applications`.

The app is ad-hoc signed, not notarized. If macOS refuses a copy that came from a download or AirDrop, right-click it and choose **Open**, or open it from the build folder.

## Data locations

| What | Where |
|---|---|
| Accounts and preferences | `~/Library/Application Support/org.fuchss.hermod/accounts.toml` |
| Mail store | `~/Library/Application Support/org.fuchss.hermod/` (`index.sqlite`, `blobs/`) |
| Passwords | the login Keychain, service `org.fuchss.hermod`, one item per account id |
| Opened attachments | a folder `opened-attachments` in Hermod's cache folder |

## Desktop integration

- The Dock icon shows the unread count of all INBOXes; notifications for new mail come from Notification Center.
- To make Hermod the default mail app: Apple Mail → Settings → General → Default email reader → Hermod. This needs the app bundle, not a binary started from the terminal.
- `⌘Q` asks every open compose window to save its draft before Hermod quits.
- Saved and opened attachments get the quarantine attribute, so Gatekeeper checks them.

## GnuPG

Install it with `brew install gnupg` (and `pinentry-mac` for a passphrase dialog). Hermod finds `gpg` and `gpgsm` on `PATH` or in `/opt/homebrew/bin` and `/usr/local/bin`, which matters because apps started from Finder do not get your shell's `PATH`.
