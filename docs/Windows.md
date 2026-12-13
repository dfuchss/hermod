# Windows

Hermod is meant to run on Windows 10 and 11, and the CI workflow runs `scripts/check.sh` there (it is currently disabled), but it has not been used on Windows yet. What follows is what the code does.

Build it as described in [Building](Building.md#linux-and-windows); it needs the WebView2 runtime and the Microsoft C++ build tools.

## Data locations

| What | Where |
|---|---|
| Accounts and preferences | `%APPDATA%\org.fuchss.hermod\accounts.toml` |
| Mail store | `%APPDATA%\org.fuchss.hermod\` |
| Passwords | the Credential Manager, service `org.fuchss.hermod` |

## Desktop integration

- Windows has no number badge: the taskbar button gets a red dot while there is unread mail.
- Default mail app: Settings → Apps → Default apps → Hermod.
- Opened and saved attachments get a `Zone.Identifier` (from the internet), so Office opens them in protected view. This code has not been compiled or tested on Windows yet.

## GnuPG

Install [Gpg4win](https://gpg4win.org/) or GnuPG 2.4 or newer. Hermod finds `gpg.exe` and `gpgsm.exe` on `PATH`, through the install directory GnuPG's installer writes to the registry, or in `C:\Program Files\GnuPG\bin`. A GnuPG built for MSYS or Cygwin, such as the one in Git for Windows (`Git\usr\bin`), is skipped: it does not use your Gpg4win keyring.

Passphrases are asked by gpg-agent's own pinentry, the one Gpg4win installs; Hermod never supplies or replaces it. Before each gpg or gpgsm run Hermod starts gpg-agent (and keyboxd or dirmngr when they are used) with `gpgconf --launch`: GnuPG on Windows loses a run's status output when gpg starts a daemon itself.

gpgsm reads its standard input as text on Windows, so Hermod hands it a message through a named pipe only you and the system can open (no file on disk).

Building from a clone made before `.gitattributes` kept the test fixtures byte for byte? Delete `crates/*/tests/fixtures` and `crates/mime/tests/corpus` and run `git checkout -- crates` (or clone afresh): with CRLF line ends the frozen schema dumps and the signed test mail no longer match.
