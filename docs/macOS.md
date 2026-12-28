# macOS

Hermod runs on macOS 14 or later, on Apple silicon and Intel, and uses the system's WebKit.

## Install

Download `hermod-macos-arm64.zip` (Apple silicon) or `hermod-macos-x86_64.zip` (Intel) from the [latest release](https://github.com/<<REPO>>/releases/latest). `SHA256SUMS` holds the checksums (`shasum -a 256 -c SHA256SUMS`).

1. Unzip the file and move **Hermod.app** into your **Applications** folder.
2. Start Hermod. The app is ad-hoc signed, not signed with an Apple certificate or notarized, so macOS blocks the first start. Click **Done**.
3. Open **System Settings** > **Privacy & Security**, scroll to **Security**, click **Open Anyway** next to the note about Hermod and confirm with your login password. (On older macOS versions: right-click the app, choose **Open**, then **Open**.)

If macOS says Hermod is "damaged and can't be opened", clear the quarantine flag once: `xattr -cr /Applications/Hermod.app`. You only need to do this once.

Hermod updates itself from the releases (About Hermod: check, install, switch automatic checks off) when it lies in `/Applications` or `~/Applications`. To build it yourself, see [Building](Building#macos).

## Data locations

| What | Where |
|---|---|
| Accounts and preferences | `~/Library/Application Support/org.fuchss.hermod/accounts.toml` |
| Mail store | `~/Library/Application Support/org.fuchss.hermod/` (`index.sqlite`, `blobs/`) |
| Passwords | the login Keychain, service `org.fuchss.hermod.secrets`, one item for all accounts |
| Opened attachments | a folder `opened-attachments` in Hermod's cache folder |

## Desktop integration

- The Dock icon shows the unread count of all INBOXes; notifications for new mail come from Notification Center.
- To make Hermod the default mail app: Settings → General → Desktop integration → Mail links → **Set as default**; macOS may ask you to confirm. This needs the app bundle, not a binary started from the terminal.
- `⌘Q` asks every open compose window to save its draft before Hermod quits.
- Saved and opened attachments get the quarantine attribute, so Gatekeeper checks them.

## GnuPG

Install it with `brew install gnupg` (and `pinentry-mac` for a passphrase dialog). Hermod finds `gpg` and `gpgsm` on `PATH` or in `/opt/homebrew/bin` and `/usr/local/bin`, which matters because apps started from Finder do not get your shell's `PATH`.
