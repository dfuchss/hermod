# Encryption and signatures

Hermod signs, encrypts, verifies and decrypts mail with **OpenPGP** (PGP/MIME) and **S/MIME**. It does not do the cryptography itself: it calls your own GnuPG, `gpg` for OpenPGP and `gpgsm` for S/MIME, so your keyring, keybox, trust settings, `gpg-agent` and pinentry are used. GnuPG 2.4 or newer is required. Hermod looks for it on `PATH`, then in the usual install locations (`/opt/homebrew/bin` and `/usr/local/bin` on macOS; on Windows the GnuPG install directory from the registry and `C:\Program Files\GnuPG\bin`).

![An encrypted and signed message with its security badges](screenshots/security-light.png)

## Reading

Small badges beside the sender show what Hermod found, each with its scheme (OpenPGP or S/MIME); hover one for the reason, click the signature badge for the details (signer, key or certificate, chain, revocation), which open under the addresses.

| Badge | Meaning |
|---|---|
| **Signed** (green) | A verified signature: a good signature over the whole message, by a verified key (OpenPGP) or a certificate that chains to a trusted root (S/MIME), whose address equals the From address. |
| **Unverified** (yellow) | The signature is good, but the key is not verified, the certificate's chain is not trusted, the key or signature expired, or the signer is not the sender. |
| **Bad signature** (red) | An invalid signature: the message was changed, or the key or certificate is revoked. |
| **Encrypted** | The message was encrypted and is decrypted for this view; *Not decrypted* when it stays locked (a note below says why). |
| **Subject encrypted** | The real subject was inside the encryption (protected headers); the list shows *Encrypted subject*. |

The worst signature in a message decides. Only a signature over the whole message counts as the sender's; signed or encrypted parts inside an otherwise plain message are marked as such and not decrypted automatically.

- Encrypted mail is decrypted when you open it; `gpg` may ask for your passphrase through its pinentry. Background work never asks. Decrypted text is kept in memory only: it is not stored, not indexed and not searchable.
- Only a message whose top level is encrypted is decrypted, and OpenPGP mail without an integrity check is refused (EFAIL). Inline PGP is never decrypted.
- S/MIME mail is normally encrypted without an integrity check (EnvelopedData). Hermod therefore shows decrypted S/MIME mail as plain text only, without HTML, attachments or remote images, and says so in a note; that does not mean the message was changed.
- S/MIME certificates are not checked for revocation unless you switch on online checks per account (Settings → Security); the details then say *revocation not checked*.
- Certificates included in signed S/MIME mail are imported into your keybox. Hermod never marks a root certificate as trusted: that stays a manual step in GnuPG's `trustlist.txt`.

### Domain check (DKIM and DMARC)

A **DKIM** badge shows whether the sender's domain vouches for the message (green when DMARC passes, red when it fails or the signature is broken, a quiet *No DKIM* for unsigned mail; click it for each signature and the DMARC verdict): Hermod checks the DKIM signatures over the stored bytes and the domain's DMARC policy, with its own DNS lookups. A message whose domain fails DMARC with a `quarantine` or `reject` policy gets a warning banner. A DKIM signature only counts for the sender if its domain is the From domain or one below it.

Hermod checks a signature's expiry (`x=`) against today's date, the first time the message is checked, and before anything else of the signature. Older mail, for example after adding an account or importing a mailbox, therefore often shows *Signature not usable* with "Expired on …; Hermod checks signatures against today's date, so it could not verify this one." Such a signature was never verified, and anyone can add one with a past expiry, so it does not count: when the From domain's only signatures have expired, DMARC still fails (with the note "No signature could be checked because it has expired"), and a `quarantine` or `reject` policy still shows the warning.

Your own mail gets no badge. Messages in Sent and Drafts (found by their special-use flag, else by name) are not checked at all. Mail from one of your own addresses in any other folder is checked like any other, because anyone can put your address in From: the badge stays hidden while the check runs and when it verifies your domain, and shows as for any mail when it fails or finds no aligned signature, so a forgery of your address stands out.

The check is cached, never delays the reader, and can be switched off per account (*Check DKIM*); it asks DNS, which tells the resolver which domains mail you. `Authentication-Results` headers of your own server are shown only if you enter its authserv-id (*Own server's authserv-id*); without it, such headers are ignored, because a server that adds none of its own would pass on one the sender forged.

The verified domain is also what lets remote images of a listed sender load on their own, what invitations need before they change a stored event, and what Autocrypt needs.

### Look-alike addresses

A sender whose domain has non-ASCII characters is shown in its ASCII (punycode) form, with a warning, so `pаypal.example` with a Cyrillic *а* cannot pass as the real one. Links always show the host in punycode as well.

## Writing

The compose window has **Sign** and **Encrypt**, and the scheme switch (**OpenPGP** or **S/MIME**) when both schemes can be used for the message: gpg and gpgsm are installed, and for each scheme you have an own key or every recipient has one. Otherwise the one usable scheme is used without a switch.

![Settings → Security: the protection scheme, own keys and defaults per account](screenshots/settings-security-light.png)

- New messages start signed or encrypted as set per account and scheme (Settings → Security). If the recipients' keys decide the scheme (all have only OpenPGP keys, or only S/MIME certificates), it is chosen for you; otherwise the account's preferred scheme is used, and with recipients of both kinds Hermod asks.
- With Encrypt on, every recipient needs a key. The panel *Encryption keys* lists them: verified, unverified, from Autocrypt, missing or changed. For a missing OpenPGP key, *Look up on the network* asks the Web Key Directory and then your keyserver (with your own `dirmngr.conf`, so a Tor or proxy setup applies); you choose which key to import. Nothing is looked up without that click.
- Encrypted mail is also encrypted to your own key, so you can read it in Sent. **Without an own key** of the scheme, Sign is unavailable but Encrypt works: the message is encrypted to the recipients only, so nobody else can read it, and neither can you, not even your copy in Sent. The compose window says so while Encrypt is on. Bcc recipients are hidden: with OpenPGP through hidden recipients, with S/MIME by a separate copy per Bcc recipient.
- **Pinned keys.** The first key used for an address is pinned (per address and scheme). If the best key for that address changes later, sending stops with *Key changed* until you confirm the new key. Pins are listed in Settings → Security, where they can be forgotten.
- If an account encrypts by default, turning Encrypt off is an explicit choice; a reply to encrypted mail with encryption off shows a warning.
- Signed or encrypted messages carry **protected headers** (RFC 9788): the subject, sender and recipients are inside the signature or the encryption. Encrypted mail goes out with the subject `[...]`. The real subject is also marked in the older format (`protected-headers="v1"`) that Thunderbird reads, and Hermod shows it for encrypted mail that has only that. A From address inside that differs from the outer one is shown as a warning.
- The own key or certificate is the one set in Settings → Security (see [Your own key](#your-own-key)), or else the only secret key (or usable certificate) for the sender address.

## Autocrypt

Autocrypt (Level 1) exchanges OpenPGP keys in mail headers, so you can encrypt to people without looking up keys. Per account (Settings → Security → *Autocrypt*):

- **On** (default): outgoing mail carries your key (a minimal export) in an `Autocrypt` header, and keys from other people's headers are used for addresses with no key in your keyring.
- **Mutual**: as *On*, and you tell others you prefer encrypted mail; the compose window then suggests encryption when every recipient prefers it too. It only suggests, it never switches Encrypt on.
- **Off**: no header; keys already seen are not used.

Autocrypt keys are never imported into your GnuPG keyring; they live in Hermod's store, are always shown as unverified, and are pinned like any other key, so a changed one stops sending. A key is learned only from mail whose DKIM signature covers the Autocrypt header and aligns with the From domain, never from Junk, mailing lists or bulk mail. Providers that do not sign the Autocrypt header (for example Gmail) therefore teach no keys. Keys gossiped in encrypted group mail are used only from messages with a valid signature by the sender.

## Encrypted drafts

Whenever the account has an own key or certificate of the message's scheme, every draft is encrypted to it (and to nobody else) before it is stored locally or on the server, whether or not the message will be encrypted when it is sent; only the subject `[...]`, the sender, the date and the Message-ID stay outside. Opening it again decrypts it, which may ask for your passphrase. Sign and Encrypt are kept beside the draft on this computer and come back as you left them; a draft taken over from the server on another computer opens with Encrypt on. For a draft of mail that is not going to be encrypted, the Drafts list on this computer still shows its subject and recipients.

Without an own key, drafts are saved unencrypted, also those of mail that will be encrypted when sent; the compose window says so while Encrypt is on, and *Saved* (not *Saved encrypted*) shows how it was kept. A reply to encrypted mail is never saved unencrypted: without an own key it is not saved at all. An own key that exists but cannot be used (several candidates, a configured one missing) does not let the draft of an encrypted message be saved in plaintext either; the draft of mail that is not going to be encrypted is then saved unencrypted, as it is when the own key cannot encrypt (a signing-only key).

Encrypted mail held for undo is kept as such a draft too, so *Undo* opens it again without plaintext ever reaching the disk. Without an own key, what you wrote is kept in memory only while the mail is held (never on the disk or the server); if Hermod quits meanwhile, the mail is sent as usual and can no longer be undone.

## Your own key

After you add an account that can send, Hermod offers to set up your OpenPGP key; the same dialog is in Settings → Security. It looks in your GnuPG keyring for secret keys that can sign, are not expired or revoked, and have a user ID for exactly the account's address (or one of its identities).

- **One or several fit:** confirm the key, or pick one.
- **None fits:** *Create a key* makes an Ed25519 key with an encryption subkey, valid for two years; GnuPG's own pinentry asks for the passphrase, Hermod never sees it. *Import a key file* reads a secret key exported from GnuPG or another app; the file must hold only keys and user IDs of your account's addresses, and user IDs for other addresses are left out. *Skip* leaves it for later.

![The key step after adding an account](screenshots/key-setup-light.png)

Using a key sets it as the account's signing key and turns on *Sign new mail by default*; *Encrypt new mail by default* is yours to tick, since it needs every recipient to have a key.

In Settings → Security you can also **back up** the key: export the public key, or, after a warning, the secret key, to a file you choose. A key that expires within 30 days shows a warning there and once at startup; a subkey that expires earlier than its key counts.

For S/MIME, *Import .p12…* reads a `.p12` or `.pfx` file with your certificate and secret key (GnuPG asks for its passphrase) and shows its subject, issuer and expiry. Trusting the root certificate stays a manual step in GnuPG.

Other keys and certificates are managed with GnuPG itself (for example `gpg --import`, or GPG Suite and Kleopatra). The command-line client can import S/MIME certificates and PKCS#12 files:

```sh
cargo run -p hermod-cli -- smime import --pkcs12 me.p12
cargo run -p hermod-cli -- smime list
cargo run -p hermod-cli -- verify message.eml   # checks a message as the reader would
```

Publishing a key to a keyserver is not part of Hermod.
