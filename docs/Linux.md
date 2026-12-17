# Linux

Hermod is meant to run on Linux and has been tried on a KDE Plasma 6 (Wayland) desktop with the AppImage and a debug build; it has not been used on other desktops. There are no prebuilt downloads: build the packages yourself.

## Data locations

| What | Where |
|---|---|
| Accounts and preferences | `~/.config/org.fuchss.hermod/accounts.toml` (`$XDG_CONFIG_HOME`) |
| Mail store | `~/.local/share/org.fuchss.hermod/` (`$XDG_DATA_HOME`) |
| Passwords | the Secret Service (GNOME Keyring, KWallet), service `org.fuchss.hermod`; without one, Hermod asks once per session |

## Desktop integration

- Desktops with the launcher badge API show the unread count.
- `Ctrl+P` prints the open message.
- Default mail app: `xdg-mime default <Hermod's .desktop file> x-scheme-handler/mailto`.
- App menu entry: the AppImage and the release binary come without one. Settings → General → App menu entry (not shown for builds from source) installs `org.fuchss.hermod.desktop` (it starts the running AppImage or binary and handles `mailto:`) in `$XDG_DATA_HOME/applications` and Hermod's icons in `$XDG_DATA_HOME/icons/hicolor` (default `~/.local/share`), for you only; Uninstall removes exactly these files. It replaces an entry of that name you wrote yourself, and offers Update when the entry starts another copy of Hermod. KDE Plasma is told about the new icons at once.
- Linux has no "downloaded from the internet" mark, so legacy Office attachments (`.doc`, `.xls`, `.ppt`, `.rtf`) are only saved, not opened.

## KDE and Wayland

On KDE Plasma (Wayland) the window follows the system's light or dark theme, scales on HiDPI screens, and a second launch brings the running Hermod forward. Notifications and passwords (through KWallet's Secret Service) work. Not yet nice: there is no tray icon, and the file and print dialogs are GTK's, not KDE's.

## Passwords

Hermod stores passwords in the Secret Service: GNOME Keyring, or KWallet through its Secret Service (`ksecretd`), where the entry is labelled `keyring:<account>@org.fuchss.hermod`. If neither runs, it asks once per session.

## GnuPG

Install GnuPG 2.4 or newer from your distribution (Debian/Ubuntu: `gnupg` and `gpgsm`; Fedora: `gnupg2` and `gnupg2-smime`); Hermod finds them on `PATH` and reads mail without them. Creating a key needs a pinentry program for your desktop.

**libksba older than 1.9** (Fedora 1.8): `gpgsm` cannot read S/MIME mail encrypted with AES-GCM; see [Known limitations](Known-Limitations.md). OpenPGP is not affected.
