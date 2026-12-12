# Troubleshooting

| Problem | What to do |
|---|---|
| macOS refuses to open Hermod | The app is ad-hoc signed: right-click it and choose Open, see [macOS](macOS.md). |
| "The mail store … is in use by another Hermod process" | Only one Hermod (app or `hermod-cli`) may use a data directory at a time; quit the other one. |
| Hermod does not start and names the store as foreign or from before the schema freeze | The data directory was created by a development build before the freeze, or by something else. Quit Hermod, move the directory away (see [Settings](Settings.md) and [Privacy and security](Privacy-and-Security.md#where-your-data-lives) for where it is) and start again; mail on the server is synced again, local-only mail, drafts and outbox are lost. A newer schema means the store was opened by a newer Hermod. |
| Autodiscovery finds nothing | Enter the settings manually. If your domain publishes no autoconfig file or SRV records, check that the provider database lookup is on (Settings → Accounts). |
| The add-account dialog says the provider needs a sign-in through its website (OAuth2) | Not supported yet; use an app password if the provider offers one ([Known limitations](Known-Limitations.md)). |
| Hermod asks for the password every start (Linux) | No Secret Service is running; start GNOME Keyring or KWallet. |
| The server refused the password | Hermod stops trying it; enter the new one in the prompt, or edit the account in Settings → Accounts. |
| A sent message is in the outbox as "may have been sent" | The connection broke after the server took the message. Check the recipient's or your Sent folder before you retry, to avoid sending it twice. |
| Signed or encrypted mail shows no verdict, or encrypting fails | GnuPG 2.4 or newer must be installed where Hermod finds it (`PATH`, `/opt/homebrew/bin`, `/usr/local/bin`; on Windows the GnuPG install directory). See [Encryption](Encryption.md). |
| Sending stops with "Key changed" | The recipient's key differs from the pinned one. Check it with the recipient, then confirm it; pins are in Settings → Security. |
| An S/MIME signature stays yellow | The certificate's root is not trusted in GnuPG (`trustlist.txt`), or the certificate does not match the From address. |
| Remote images of a listed sender do not load | They load on their own only if the message's domain is verified by DKIM/DMARC and the mail is not encrypted; use *Load once*. |
| An invitation's buttons are disabled | The message would change a stored event but its sender could not be verified; tick *I'm sure this came from …* only if you are. |
| No notifications | Settings → General → Notifications, and the system's notification settings for Hermod. Only new mail in an INBOX is announced. |
| A contact or event shows a conflict banner | It changed on the server while your change waited; choose *Keep mine* or *Take theirs*. |
