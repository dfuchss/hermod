## Download

| Machine | File |
|---|---|
| Mac with Apple silicon (macOS 14 or later) | [`hermod-macos-arm64.zip`](https://github.com/dfuchss/hermod/releases/download/{{tag}}/hermod-macos-arm64.zip) |
| Mac with Intel (macOS 14 or later) | [`hermod-macos-x86_64.zip`](https://github.com/dfuchss/hermod/releases/download/{{tag}}/hermod-macos-x86_64.zip) |
| Linux, 64-bit Intel/AMD | [`hermod-linux-x86_64.AppImage`](https://github.com/dfuchss/hermod/releases/download/{{tag}}/hermod-linux-x86_64.AppImage), or the small [`hermod-linux-x86_64`](https://github.com/dfuchss/hermod/releases/download/{{tag}}/hermod-linux-x86_64) that uses your system's libraries |
| Linux, 64-bit ARM | [`hermod-linux-aarch64.AppImage`](https://github.com/dfuchss/hermod/releases/download/{{tag}}/hermod-linux-aarch64.AppImage), or the small [`hermod-linux-aarch64`](https://github.com/dfuchss/hermod/releases/download/{{tag}}/hermod-linux-aarch64) that uses your system's libraries |
| Windows 10 and 11, 64-bit Intel/AMD | [`hermod-windows-x86_64.exe`](https://github.com/dfuchss/hermod/releases/download/{{tag}}/hermod-windows-x86_64.exe) |

[`SHA256SUMS`](https://github.com/dfuchss/hermod/releases/download/{{tag}}/SHA256SUMS) holds the checksums of all files. Hermod updates itself from later releases (About Hermod: check, install, switch automatic checks off), so you only download it once.

For OpenPGP and S/MIME, install GnuPG 2.4 or newer (macOS: `brew install gnupg`, Windows: [Gpg4win](https://gpg4win.org/), Linux: `gnupg` and `gpgsm` from your distribution). Hermod reads and sends plain mail without it.

## Install

### macOS

> **These builds are only ad-hoc signed**, not signed with an Apple certificate or notarized, so macOS blocks the
> first start of Hermod. You only need to do this once.

1. Unzip the file and move **Hermod.app** into your **Applications** folder (Hermod updates itself only from there or from `~/Applications`).
2. Start Hermod. macOS blocks it. Click **Done**.
3. Open **System Settings** > **Privacy & Security**, scroll to **Security**, click **Open Anyway** next to the note about Hermod and confirm with your login password.

If macOS says Hermod is "damaged and can't be opened", clear the quarantine flag once: `xattr -cr /Applications/Hermod.app`.
Checksums: `shasum -a 256 -c SHA256SUMS`.

### Linux

The AppImage brings its own WebKitGTK. Make it executable and start it:

```bash
chmod +x hermod-linux-x86_64.AppImage
./hermod-linux-x86_64.AppImage
```

AppImages need FUSE 2 (`libfuse2` on Debian/Ubuntu, `fuse` on Fedora); without it, start Hermod with
`--appimage-extract-and-run`. Checksums: `sha256sum -c SHA256SUMS --ignore-missing`.

The plain binary (`hermod-linux-x86_64` or `hermod-linux-aarch64`) is much smaller but needs WebKitGTK 4.1 and GTK 3
from your distribution (Debian/Ubuntu: `libwebkit2gtk-4.1-0`, `libgtk-3-0`):

```bash
install -Dm755 hermod-linux-x86_64 ~/.local/bin/hermod
hermod
```

Settings → General → Desktop integration adds Hermod to your desktop's app menu and makes it the app for `mailto:` links.

### Windows

Hermod needs the WebView2 Runtime, which Windows 11 and current Windows 10 include. It is a single program file
without an installer: move it to a folder of your own and start it from there. Settings → General → Desktop integration
adds it to the Start menu and registers it for `mailto:` links.

> **This build is not signed**, so Windows SmartScreen warns on the first start of a downloaded copy
> ("Windows protected your PC"). Click **More info**, then **Run anyway**.

Checksums: `sha256sum -c SHA256SUMS --ignore-missing` in Git Bash, or compare with
`Get-FileHash hermod-windows-x86_64.exe` in PowerShell.
