# Releasing

Hermod has no releases yet, and the repository has no release workflow (CI is disabled). This page is what a release needs, for the day there is one: release builds update themselves from the repository's GitHub Releases through [tauri-self-update](https://github.com/dfuchss/tauri-self-update) (pinned by tag in the workspace `Cargo.toml`), so every release has to contain the files the updater looks for, named the way it expects.

## How the update works

A release build asks `https://api.github.com/repos/dfuchss/hermod/releases/latest` shortly after the start and every six hours (*Check automatically* in About Hermod switches that off), or when *Check now* is clicked there. Drafts and pre-releases are never offered. A newer release's file for the running machine is downloaded, checked against the release's `SHA256SUMS` and staged next to the installation; *Quit and update* (on macOS *Restart and update*) quits Hermod as the app menu's Quit does (compose windows save their drafts first), and the app itself, started again as `hermod --hermod-apply-update`, swaps the installations after the exit. Releases are unsigned: the checksums guard against broken or swapped downloads, not against a compromised release.

The About dialog shows the state; a dot on the Help button in the sidebar footer tells that an update is available. A failed check (no network, no release) shows only there, as the status line, never as a toast. Debug builds, and with them the demo and the UI tests, have no updater at all: the backend leaves the plugin out and the UI shows the library's offline status, so they never ask GitHub.

**The repository must be public.** The updater asks GitHub without a token, which cannot see a private repository: while `dfuchss/hermod` is private, every check ends with the status "Update failed: GitHub: http status: 404" in About Hermod, and nothing is ever offered. A public repository without a release answers 404 too.

## What a release contains

The tag is `vX.Y.Z` and equals `version` in the workspace `Cargo.toml` (`tauri.conf.json` has no version of its own and inherits it). Pre-release versions (`1.0.0-rc.1`) turn the updater off in that build.

| Asset | Content | Updates itself when |
|---|---|---|
| `hermod-macos-arm64.zip`, `hermod-macos-x86_64.zip` | `Hermod.app` (`cargo tauri build --bundles app`, re-signed ad hoc with `codesign --force --deep --sign -`), zipped with `ditto -c -k --keepParent Hermod.app hermod-macos-arm64.zip` | it lies in `/Applications` or `~/Applications` |
| `hermod-linux-x86_64.AppImage`, `hermod-linux-aarch64.AppImage` | the AppImage (`--bundles appimage`), executable | it runs as the AppImage, in a folder the user may write to |
| `hermod-linux-x86_64`, `hermod-linux-aarch64` | the plain binary (`--no-bundle`), executable; needs WebKitGTK 4.1 from the system | it runs as that binary, in a folder the user may write to |
| `hermod-windows-x86_64.exe` | the portable executable (`--no-bundle`, no installer) | it runs as that file, in a folder the user may write to |
| `SHA256SUMS` | `sha256sum` output over all of the above (`<digest>  <file name>`, no directories) | — |

A release without a machine's file, or without its line in `SHA256SUMS`, is only announced there. The macOS bundle's `CFBundleIdentifier` must be `org.fuchss.hermod` and its `CFBundleShortVersionString` the release version; Tauri writes both from `tauri.conf.json`.

## Building a release

The shared reusable workflow `tauri-build.yml` of [dfuchss/actions](https://github.com/dfuchss/actions/wiki/Tauri-Workflows), which PRism uses, builds exactly these files, checks the tag against the Cargo version and the bundle identifier, writes `SHA256SUMS` and publishes the release. Before using it here, Hermod would need:

- a caller `.github/workflows/release.yml` (on tags `v*`, `contents: write` for the job only) with `package: hermod`, `app-name: Hermod`, `bundle-id: org.fuchss.hermod`;
- a `CHANGELOG.md` with a section per version and `.github/release-install.md` for the download part of the notes, as PRism has;
- the repository made public (see above), and CI enabled.

Release steps, once that exists: set the version in the workspace `Cargo.toml`, run `scripts/check.sh`, commit, then push a signed tag (`git tag -s vX.Y.Z -m "vX.Y.Z"`, `git push origin vX.Y.Z`) and check the published release: assets, `SHA256SUMS`, notes.

## Trying an update by hand

`HERMOD_DEV_RELEASE_DIR` names a folder to update from instead of GitHub (release builds; debug builds have no updater). It holds what a release holds, plus the `release.json` of GitHub's `releases/latest` answer (`tag_name`, `html_url`, `assets` with `name`, `browser_download_url` and `size`); every download URL is served from the file named like its last path segment. Install an older release build in `/Applications`, put a newer one in the folder and start the old one with the variable set.
