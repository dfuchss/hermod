# Windows

Hermod runs on Windows 10 and 11 (x86_64) and uses the WebView2 Runtime, which Windows 11 and current Windows 10 include.

## Install

Download `hermod-windows-x86_64.exe` from the [latest release](https://github.com/<<REPO>>/releases/latest). It is a single portable program without an installer: move it to a folder of your own and start it from there. `SHA256SUMS` holds the checksums (`sha256sum -c SHA256SUMS --ignore-missing` in Git Bash, or compare with `Get-FileHash hermod-windows-x86_64.exe` in PowerShell).

The build is not signed, so Windows SmartScreen warns on the first start of a downloaded copy ("Windows protected your PC"). Click **More info**, then **Run anyway**.

Hermod updates itself from the releases (About Hermod) when it runs from that file in a folder you may write to. To build it yourself, see [Building](Building#linux-and-windows); that needs the Microsoft C++ build tools.

## Data locations

| What | Where |
|---|---|
| Accounts and preferences | `%APPDATA%\org.fuchss.hermod\accounts.toml` |
| Mail store | `%APPDATA%\org.fuchss.hermod\` |
| Passwords | the Credential Manager, service `org.fuchss.hermod.secrets`, one entry for all accounts |

## Desktop integration

- Windows has no number badge: the taskbar button gets a red dot while there is unread mail.
- Start menu: Settings → General → Desktop integration → **Install** adds a shortcut for you only and registers Hermod for `mailto:` links; **Uninstall** removes both. If you move the program file, **Update** points them to the new place.
- Default mail app: after that, **Open Windows settings…** beside Mail links; choose Hermod for MAILTO there. Windows lets only you change a default.
- Opened and saved attachments get a `Zone.Identifier` (from the internet), so Office opens them in protected view.

## GnuPG

Install [Gpg4win](https://gpg4win.org/) or GnuPG 2.4 or newer. Hermod finds `gpg.exe` and `gpgsm.exe` on `PATH`, through the install directory GnuPG's installer writes to the registry, or in `C:\Program Files\GnuPG\bin`. A GnuPG built for MSYS or Cygwin, such as the one in Git for Windows (`Git\usr\bin`), is skipped: it does not use your Gpg4win keyring.

Passphrases are asked by gpg-agent's own pinentry, the one Gpg4win installs; Hermod never supplies or replaces it. Before each gpg or gpgsm run Hermod starts gpg-agent (and keyboxd or dirmngr when they are used) with `gpgconf --launch`: GnuPG on Windows loses a run's status output when gpg starts a daemon itself.

gpgsm reads its standard input as text on Windows, so Hermod hands it a message through a named pipe only you and the system can open (no file on disk).

Building from a clone made before `.gitattributes` kept the test fixtures byte for byte? Delete `crates/*/tests/fixtures` and `crates/mime/tests/corpus` and run `git checkout -- crates` (or clone afresh): with CRLF line ends the frozen schema dumps and the signed test mail no longer match.
