# Screenshots

`scripts/screenshots.sh` takes the screenshots in `docs/screenshots/` (used by the README and these pages) with demo data only. It reuses the harness of the [UI tests](Checks.md#ui-tests-in-a-browser): the UI runs in headless WebKit, and its commands go to a hidden demo build of the app with fictional accounts on in-memory fake servers, a throwaway data directory and a mock keychain. No window opens, and nothing real is read or written.

The specs are in `app/ui-tests/screenshots/` with their own configuration, `app/ui-tests/playwright.screenshots.config.js`, so a normal `scripts/ui-test.sh` run never takes them. Each screen is saved at 1280×800 (rendered at twice the resolution) in the light and the dark theme, as `<name>-light.png` and `<name>-dark.png`. The script then scales them to 1600 pixels wide and recompresses them with ImageMagick (`magick`); without it, they are copied unchanged.

| Name | Screen |
|---|---|
| `main` | Main window with the message list and a message with attachments |
| `security` | An encrypted, signed message with its security badges |
| `reader-large` | The reader with the size and the Download button of a message too large to download by itself (the demo lowers the limits to 4 MB) |
| `invitation` | An invitation card in the reader |
| `compose`, `compose-recipients` | The compose window with Markdown and a completed recipient, and with two recipient chips |
| `add-account` | The add-account dialog with settings found by autodiscovery |
| `calendar` | The calendar's week |
| `contacts` | A contact card |
| `settings`, `settings-security` | Settings: General and Security |
| `settings-signatures` | Settings: Signatures |
| `settings-rules`, `rule-editor` | Settings: Rules with one rule, and the rule editor |
| `settings-storage` | Settings: Storage (download options per account and folder) |
| `key-setup` | The OpenPGP key step after adding an account |
| `import-export` | The summary after importing an mbox file into a folder |

It needs what `scripts/ui-test.sh` needs (Rust, Trunk, Node.js) plus `gpg` and `gpgsm` for the signed and encrypted demo mail. Arguments go to `playwright test`, e.g. `scripts/screenshots.sh -g compose` takes only the compose window.
