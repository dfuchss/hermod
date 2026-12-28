# Linux

Hermod runs on Linux with WebKitGTK 4.1, on x86_64 and aarch64. It has been tried on a KDE Plasma 6 (Wayland) desktop, not widely on others.

## Install

Hermod comes in two forms: the AppImage, which brings its own libraries, and a plain binary, much smaller, which uses the libraries of your system. Download one for your machine from the [latest release](https://github.com/<<REPO>>/releases/latest):

| Machine | AppImage | Binary |
|---|---|---|
| 64-bit Intel/AMD | `hermod-linux-x86_64.AppImage` | `hermod-linux-x86_64` |
| 64-bit ARM | `hermod-linux-aarch64.AppImage` | `hermod-linux-aarch64` |

`SHA256SUMS` holds the checksums (`sha256sum -c SHA256SUMS --ignore-missing`).

**AppImage.** Make it executable and start it:

```sh
chmod +x hermod-linux-x86_64.AppImage
./hermod-linux-x86_64.AppImage
```

AppImages need FUSE 2 (`libfuse2` on Debian/Ubuntu, `fuse` on Fedora); without it, start Hermod with `--appimage-extract-and-run`.

**Binary.** It needs WebKitGTK 4.1 and GTK 3 from your distribution (Debian/Ubuntu: `libwebkit2gtk-4.1-0`, `libgtk-3-0`). Put it in a folder of your own:

```sh
install -Dm755 hermod-linux-x86_64 ~/.local/bin/hermod
hermod
```

Both update themselves from the releases (About Hermod) when they run from a folder you may write to. Neither brings an app menu entry; Settings → General → Desktop integration adds one (see below).

## Data locations

| What | Where |
|---|---|
| Accounts and preferences | `~/.config/org.fuchss.hermod/accounts.toml` (`$XDG_CONFIG_HOME`) |
| Mail store | `~/.local/share/org.fuchss.hermod/` (`$XDG_DATA_HOME`) |
| Passwords | the Secret Service (GNOME Keyring, KWallet), service `org.fuchss.hermod.secrets`, one entry for all accounts; without one, Hermod asks once per session |

## Desktop integration

- Desktops with the launcher badge API show the unread count.
- `Ctrl+P` prints the open message.
- Default mail app: Settings → General → Desktop integration → Mail links → **Set as default**, once Hermod is in the app menu. It writes your choice to `mimeapps.list`, as `xdg-mime` does.
- App menu entry: the AppImage and the release binary come without one. Settings → General → Desktop integration (not shown for builds from source) installs `org.fuchss.hermod.desktop` (it starts the running AppImage or binary and handles `mailto:`) in `$XDG_DATA_HOME/applications` and its icons in `$XDG_DATA_HOME/icons/hicolor` (default `~/.local/share`), for you only; **Uninstall** removes exactly these files. It replaces an entry of that name you wrote yourself, and offers **Update** when the entry starts another copy of Hermod. KDE Plasma is told about the new icons at once.
- Linux has no "downloaded from the internet" mark, so legacy Office attachments (`.doc`, `.xls`, `.ppt`, `.rtf`) are only saved, not opened.

## KDE and Wayland

On KDE Plasma (Wayland) the window follows the system's light or dark theme, scales on HiDPI screens, and a second launch brings the running Hermod forward. Notifications and passwords (through KWallet's Secret Service) work. Not yet nice: there is no tray icon, and the file and print dialogs are GTK's, not KDE's.

## Passwords

Hermod stores passwords in the Secret Service: GNOME Keyring, or KWallet through its Secret Service (`ksecretd`), where the entry is labelled `keyring:passwords@org.fuchss.hermod.secrets`. If neither runs, it asks once per session.

## GnuPG

Install GnuPG 2.4 or newer from your distribution (Debian/Ubuntu: `gnupg` and `gpgsm`; Fedora: `gnupg2` and `gnupg2-smime`); Hermod finds them on `PATH` and reads mail without them. Creating a key needs a pinentry program for your desktop.

**libksba older than 1.9** (Fedora 1.8): `gpgsm` cannot read S/MIME mail encrypted with AES-GCM; update libksba, or use OpenPGP, which is not affected.
