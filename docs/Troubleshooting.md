# Troubleshooting

| Problem | What to do |
|---|---|
| macOS refuses to open Hermod | The app is ad-hoc signed, not notarized: allow it once under System Settings → Privacy & Security → Open Anyway, see [macOS](macOS#install). |
| Windows says "Windows protected your PC" | The program is not signed: click **More info**, then **Run anyway**, see [Windows](Windows#install). |
| "The mail store … is in use by another Hermod process" | Only one Hermod (app or `hermod-cli`) may use a data directory at a time; quit the other one. |
| Hermod does not start and names the store as foreign or from before the schema freeze | The data directory was created by a development build before the freeze, or by something else. Quit Hermod, move the directory away (see [Settings](Settings) and [Privacy and security](Privacy-and-Security#where-your-data-lives) for where it is) and start again; mail on the server is synced again, local-only mail, drafts and outbox are lost. A newer schema means the store was opened by a newer Hermod. |
| Autodiscovery finds nothing | Enter the settings manually. If your domain publishes no autoconfig file or SRV records, check that the provider database lookup is on (Settings → Accounts). A hosted domain whose `mail.<domain>` shows the hoster's certificate is offered the hoster's mail exchanger instead, to be confirmed. |
| The add-account dialog says the provider needs a sign-in through its website (OAuth2) | Not supported yet; use an app password if the provider offers one. |
| Adding an account says a server refused the login or cannot be reached | The message names the server. Check the user name, password (an app password if the provider needs one), server name and port. If the server is only down for now, **Add without checking** adds the account and Hermod connects later. |
| Hermod asks for the password every start (Linux) | No Secret Service is running; start GNOME Keyring or KWallet (on KDE, KWallet must be open and provide the Secret Service). |
| An S/MIME message cannot be decrypted on Linux | With libksba older than 1.9 (Fedora 1.8), `gpgsm` cannot read AES-GCM mail. Update libksba, or use OpenPGP. Run `gpgsm --version` to see the libksba version. |
| Creating a key does nothing or fails | GnuPG's pinentry must be able to open; install one for your desktop (`pinentry-gnome3`, `pinentry-qt`, `pinentry-mac`). |
| A message shows only its header, or "not downloaded" | The account is set to download headers only, or the mail is older or larger than the limits (Settings → Storage). Open it while online to fetch the body. Mail above 64 MiB (IMAP) or 256 MiB (POP3) is never fetched by itself: the reader shows its size and **Download (N MB)** ([Large mail](Usage#large-mail)). |
| A folder is greyed in the sidebar | It is not synced (Settings → Storage → Folders); opening it fetches it once. |
| A POP3 message is listed as "Message too large: N MB" | It stays on the server, which Hermod never deletes it from. Open it and press **Download**; if the server no longer has it, Hermod says so ([Large mail](Usage#large-mail)). |
| An imported file adds nothing | The messages are already in the folder (same Message-ID), over 64 MiB, or the file is not mbox (it must start with a `From ` line). The import report says which. |
| A rule did nothing | Rules run only on new mail in an INBOX, once per message; use *Run rules now* for old mail. A rule whose folder was deleted is turned off (Settings → Rules). |
| `Enter` in compose does not send | By design: use `⌘↩` (Ctrl+Enter). |
| The server refused the password | Hermod stops trying it; enter the new one in the prompt, or edit the account in Settings → Accounts. |
| A sent message is in the outbox as "may have been sent" | The connection broke after the server took the message. Check the recipient's or your Sent folder before you retry, to avoid sending it twice. |
| Signed or encrypted mail shows no verdict, or encrypting fails | GnuPG 2.4 or newer must be installed where Hermod finds it (`PATH`, `/opt/homebrew/bin`, `/usr/local/bin`; on Windows the GnuPG install directory). See [Encryption](Encryption). |
| Sending stops with "Key changed" | The recipient's key differs from the pinned one. Check it with the recipient, then confirm it; pins are in Settings → Security. |
| An S/MIME signature stays yellow | The certificate's root is not trusted in GnuPG (`trustlist.txt`), or the certificate does not match the From address. |
| Remote images of a listed sender do not load | They load on their own only if the message's domain is verified by DKIM/DMARC and the mail is not encrypted; use *Load once*. |
| An invitation's buttons are disabled | The message would change a stored event but its sender could not be verified; tick *I'm sure this came from …* only if you are. |
| No notifications | Settings → General → Notifications, and the system's notification settings for Hermod. Only new mail in an INBOX is announced. |
| A contact or event shows a conflict banner | It changed on the server while your change waited; choose *Keep mine* or *Take theirs*. |
