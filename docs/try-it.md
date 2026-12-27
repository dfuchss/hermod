# Trying Hermod

## The built app

A release bundle is built with:

```sh
export PATH=/opt/homebrew/opt/rustup/bin:$PATH
(cd app/src-tauri && cargo tauri build --bundles app)
```

Tauri writes it to `target/release/bundle/macos/Hermod.app` (about 24 MB, ad-hoc signed, no demo or
test features). The copy to try is kept in `target/dist/Hermod.app`: move each new bundle there, so
`target/release` can be deleted to save disk space:

```sh
rm -rf target/dist/Hermod.app && mkdir -p target/dist
mv target/release/bundle/macos/Hermod.app target/dist/
```

It is ad-hoc signed only, so Gatekeeper may complain when you open a copy that went through a
download or AirDrop; open it from the build directory, or right-click and choose Open.

## Against the Docker test servers

Fictional accounts on local servers (Dovecot, Postfix, Nextcloud, Radicale); nothing real is touched.

1. `colima start --cpu 3 --memory 3 --disk 20 --vm-type vz` (the first start pulls about 3.2 GB of images).
2. `scripts/dev-servers.sh start` (creates and seeds the servers once, about a minute).
3. Quit any running Hermod; the app is single-instance.
4. `scripts/dev-app.sh`. It uses `~/.hermod-dev/app` for the accounts file, data dir and GnuPG home, builds the debug app, starts `trunk serve` and opens Hermod. It also writes the passwords to one macOS keychain entry (service `org.fuchss.hermod.secrets`), so the keychain must be unlocked.

To run the release bundle against the same servers instead: `eval "$(scripts/dev-app.sh --env)"`, then start
`target/dist/Hermod.app/Contents/MacOS/hermod` from that shell (run `scripts/dev-app.sh --setup` once first).

Accounts:

| Account | What |
|---|---|
| `dev-alice` | IMAP + SMTP, alice@example.test; seeded mail (attachments, newsletter, PGP, S/MIME, invitations, DKIM, drafts of other clients) |
| `dev-bob` | IMAP + SMTP, bob@example.test; send from here to alice |
| `dev-carol` | POP3 + SMTP, carol@example.test |
| `dev-dave` | IMAP; wrong password on purpose (the right one is `Fictional-Dave-Pass-4`) |
| `dev-cloud` | Nextcloud: contacts and calendars (http://127.0.0.1:10080, alice / `Fictional-Cloud-Pass-34`) |
| `dev-radicale` | Radicale: a calendar |

Helpers: `scripts/dev-servers.sh send|event|contact|doveadm|status|reset` (see the script header).

Stop everything: quit the app, `scripts/dev-servers.sh stop`, `colima stop`.
Remove the app state and its keychain entry with `scripts/dev-app.sh --clean`; fresh servers with
`scripts/dev-servers.sh reset`.

## With a real account

Start Hermod and use "Add account" (IMAP/POP3 with SMTP; the password goes to the system keychain,
once the logins to the servers worked).
The accounts file and data dir are in the platform's config and data directories
(`org.fuchss.hermod`); `HERMOD_CONFIG` and `HERMOD_DATA_DIR` override them. The store schema is
frozen at v1: a data dir created before the freeze must be recreated (delete it and let Hermod
sync again; mail stays on the server).

## What is verified

- Automated: `scripts/check.sh` (fmt, clippy, unit and fake-server tests, UI build) and
  `scripts/integration.sh`, the suites against real Dovecot, Postfix, Nextcloud and Radicale in Docker
  (imap, mutations, smtp, pop3, dav, contacts_edit, calendar_edit, imip, crypto, discovery).
- The release bundle starts and shows the welcome screen on a throwaway data dir.
- Still manual: look and feel in light and dark, Thunderbird/Outlook/Mutt interop, the real
  pinentry, the real keychain, DKIM with real DNS, and Windows/Linux.

The click-through list is the [manual test checklist](manual-test-checklist) (`docs/manual-test-checklist.md`).
