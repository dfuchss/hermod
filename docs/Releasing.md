# Releasing

Hermod has no releases yet, and the repository has no release workflow (CI is disabled). This page is what a release needs, for the day there is one: release builds update themselves from the repository's GitHub Releases through [tauri-self-update](https://github.com/dfuchss/tauri-self-update) (pinned by tag in the workspace `Cargo.toml`), so every release has to contain the files the updater looks for, named the way it expects.

## How the update works

A release build asks `https://api.github.com/repos/dfuchss/hermod/releases/latest` shortly after the start and every six hours (*Check automatically* in About Hermod switches that off), or when *Check now* is clicked there. Drafts and pre-releases are never offered. A newer release's file for the running machine is downloaded, checked against the release's `SHA256SUMS` and staged next to the installation; *Quit and update* (on macOS *Restart and update*) quits Hermod as the app menu's Quit does (compose windows save their drafts first), and the app itself, started again as `hermod --hermod-apply-update`, swaps the installations after the exit. Releases are unsigned: the checksums guard against broken or swapped downloads, not against a compromised release.

The About dialog shows the state; a dot on the Help button in the sidebar footer tells that an update is available. A failed check (no network, no release) shows only there, as the status line, never as a toast. Debug builds, and with them the demo and the UI tests, have no updater at all: the backend leaves the plugin out and the UI shows the library's offline status, so they never ask GitHub. Only the non-default feature `update-testing` (below) changes that; `scripts/check.sh` makes sure no default turns it on.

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
- the repository made public (see above), and CI enabled.

The release notes are the version's section of [`CHANGELOG.md`](https://github.com/<<REPO>>/blob/main/CHANGELOG.md) plus [`.github/release-install.md`](https://github.com/<<REPO>>/blob/main/.github/release-install.md), the download table and first-start steps (`{{tag}}` stands for the tag), as in PRism.

## Changelog

Notes for the user-visible changes go under `## [Unreleased]` in `CHANGELOG.md` as they happen, in the format of [Keep a Changelog](https://keepachangelog.com/en/1.1.0/): sections *Added*, *Changed*, *Fixed*, *Security*; leave out what is empty. Versions follow [Semantic Versioning](https://semver.org/).

## Release steps

1. Set `version` in the workspace `Cargo.toml` (`tauri.conf.json` has no version of its own and inherits it) and let `Cargo.lock` follow.
2. Move the `## [Unreleased]` entries of `CHANGELOG.md` under a new `## [X.Y.Z] - YYYY-MM-DD` heading, leave an empty `## [Unreleased]` above it and update the link references at the bottom.
3. Run `scripts/check.sh`, commit and push to `main`.
4. Create a signed tag and push it: `git tag -s vX.Y.Z -m "vX.Y.Z"`, `git push origin vX.Y.Z`.
5. Check the published GitHub Release: assets, `SHA256SUMS` and the notes.

## Trying an update by hand

Builds with the cargo feature `update-testing` have the updater in debug builds too and honour `HERMOD_DEV_RELEASE_DIR`, a folder to update from instead of GitHub. The rule lives in tauri-self-update: it honours the folder only in debug builds or with its feature `dev-release-dir`, which `update-testing` turns on for release builds (the bundle below); any other build ignores the variable and asks GitHub. Shipped builds never have the feature: releases are unsigned and the folder brings its own `SHA256SUMS`, so whoever could set the variable for Hermod (a launch agent, a `.desktop` file, a shell profile) could make it install anything.

The folder holds what a release holds, plus the `release.json` of GitHub's `releases/latest` answer (`tag_name`, `html_url`, `assets` with `name`, `browser_download_url` and `size`); every download URL is served from the file named like its last path segment. Give the older build a lower version than the one in the folder, then either

- a debug build, which then updates itself: `cargo build -p hermod --features update-testing`, the UI with `(cd app/ui && trunk serve --features update-testing)` (so its updates section talks to the backend), and `HERMOD_DEV_RELEASE_DIR=<folder> target/debug/hermod`; or
- a bundle: `(cd app/src-tauri && cargo tauri build --bundles app --features update-testing)`, installed in `/Applications`, started as `HERMOD_DEV_RELEASE_DIR=<folder> /Applications/Hermod.app/Contents/MacOS/hermod`.

## Wiki

The pages of this wiki live in `docs/` of the repository; `.github/workflows/docs.yml` mirrors them into the wiki on every push to `main` that changes `docs/` (the shared `docs.yml` of [dfuchss/actions](https://github.com/dfuchss/actions)). Edit them there, not in the wiki: the next run replaces the wiki's content. Pages link to each other by page name without `.md` (`[Usage](Usage#reading-mail)`), screenshots relatively (`screenshots/main-light.png`, copied along), and links to the repository use the placeholder REPO in double angle brackets (written here in words, since the workflow replaces every occurrence with the repository name, `dfuchss/hermod`). The workflow needs the repository secret `PAT_TOKEN` (a personal access token that can push to the wiki).
