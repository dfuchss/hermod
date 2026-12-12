# Linux

Hermod is meant to run on Linux, and the CI workflow runs `scripts/check.sh` there (it is currently disabled), but it has not been used on a Linux desktop yet. What follows is what the code does.

Build it as described in [Building](Building.md#linux-and-windows); it needs WebKitGTK 4.1.

## Data locations

| What | Where |
|---|---|
| Accounts and preferences | `~/.config/org.fuchss.hermod/accounts.toml` (`$XDG_CONFIG_HOME`) |
| Mail store | `~/.local/share/org.fuchss.hermod/` (`$XDG_DATA_HOME`) |
| Passwords | the Secret Service (GNOME Keyring, KWallet), service `org.fuchss.hermod`; without one, Hermod asks once per session |

## Desktop integration

- Desktops with the launcher badge API show the unread count.
- Default mail app: `xdg-mime default <Hermod's .desktop file> x-scheme-handler/mailto`.
- Linux has no "downloaded from the internet" mark, so legacy Office attachments (`.doc`, `.xls`, `.ppt`, `.rtf`) are only saved, not opened.

## GnuPG

Install GnuPG 2.4 or newer from your distribution (Debian/Ubuntu: `gnupg` and `gpgsm`; Fedora: `gnupg2` and `gnupg2-smime`); Hermod finds them on `PATH` and reads mail without them.
