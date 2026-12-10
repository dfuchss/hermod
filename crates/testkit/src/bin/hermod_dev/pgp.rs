//! The `OpenPGP` side of the seed: keys made in a throwaway `GnuPG` home (never the user's), and
//! PGP/MIME mail signed and encrypted with them (RFC 3156), as another client would send it.

use crate::Result;
use crate::settings::address;
use base64::Engine as _;
use hermod_testkit::gnupg::GnupgHome;

/// The test keys (no passphrase): Alice reads the encrypted mail in the app, Bob signs and
/// encrypts it, Frank only announces his key in an `Autocrypt` header.
pub(crate) struct Keys {
    home: GnupgHome,
    alice: String,
    bob: String,
    frank: String,
}

impl Keys {
    pub(crate) fn generate() -> Result<Self> {
        let home = GnupgHome::new().ok_or("gpg is not installed")?;
        let alice = home.generate(&format!("Alice Example <{}>", address("alice")));
        let bob = home.generate(&format!("Bob Example <{}>", address("bob")));
        let frank = home.generate(&format!("Frank Autocrypt <{}>", address("frank")));
        Ok(Self {
            home,
            alice,
            bob,
            frank,
        })
    }

    /// Alice's secret key, armored, for the app's `GnuPG` home.
    pub(crate) fn alice_secret(&self) -> Vec<u8> {
        self.home
            .gpg(&["--armor", "--export-secret-keys", &self.alice], b"")
    }

    /// Bob's public key, armored, for the app's `GnuPG` home (his signatures verify).
    pub(crate) fn bob_public(&self) -> Vec<u8> {
        self.home.gpg(&["--armor", "--export", &self.bob], b"")
    }

    /// The `keydata` of Frank's `Autocrypt` header: his minimal key, base64, folded.
    pub(crate) fn frank_autocrypt(&self) -> String {
        let key = self.home.gpg(
            &[
                "--export",
                "--export-options",
                "export-minimal",
                &self.frank,
            ],
            b"",
        );
        fold(&base64::engine::general_purpose::STANDARD.encode(key), " ")
    }

    /// `multipart/signed` by Bob around `part` (a MIME entity with CRLF line ends).
    pub(crate) fn signed_by_bob(&self, part: &str) -> String {
        let signature = self.home.gpg(
            &[
                "--local-user",
                &self.bob,
                "--armor",
                "--detach-sign",
                "--digest-algo",
                "SHA256",
            ],
            part.as_bytes(),
        );
        let signature = crlf(&String::from_utf8_lossy(&signature));
        format!(
            "Content-Type: multipart/signed; micalg=pgp-sha256;\r\n \
             protocol=\"application/pgp-signature\"; boundary=\"signed-boundary\"\r\n\r\n\
             This is an OpenPGP/MIME signed message (RFC 4880 and 3156)\r\n\
             --signed-boundary\r\n{part}\r\n--signed-boundary\r\n\
             Content-Type: application/pgp-signature; name=\"signature.asc\"\r\n\
             Content-Description: OpenPGP digital signature\r\n\
             Content-Disposition: attachment; filename=\"signature.asc\"\r\n\r\n\
             {signature}\r\n--signed-boundary--\r\n"
        )
    }

    /// `multipart/encrypted` for Alice, signed by Bob, around `part`.
    pub(crate) fn encrypted_for_alice(&self, part: &str) -> String {
        let signer = ["--local-user", self.bob.as_str(), "--sign"];
        encrypted(&self.encrypt(part, &signer))
    }

    /// `multipart/encrypted` for Alice only, unsigned: how Thunderbird keeps an encrypted
    /// draft (body inside; recipients and subject outside).
    pub(crate) fn sealed_for_alice(&self, part: &str) -> String {
        encrypted(&self.encrypt(part, &[]))
    }

    /// Armored ciphertext of `part` for Alice, with more gpg `options`.
    fn encrypt(&self, part: &str, options: &[&str]) -> String {
        let mut arguments = vec![
            "--recipient",
            self.alice.as_str(),
            "--trust-model",
            "always",
        ];
        arguments.extend_from_slice(options);
        arguments.extend(["--armor", "--encrypt"]);
        crlf(&String::from_utf8_lossy(
            &self.home.gpg(&arguments, part.as_bytes()),
        ))
    }
}

/// The PGP/MIME `multipart/encrypted` body around armored `ciphertext`.
fn encrypted(ciphertext: &str) -> String {
    format!(
        "Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\";\r\n \
         boundary=\"encrypted-boundary\"\r\n\r\n\
         This is an OpenPGP/MIME encrypted message (RFC 4880 and 3156)\r\n\
         --encrypted-boundary\r\n\
         Content-Type: application/pgp-encrypted\r\n\
         Content-Description: PGP/MIME version identification\r\n\r\n\
         Version: 1\r\n\r\n\
         --encrypted-boundary\r\n\
         Content-Type: application/octet-stream; name=\"encrypted.asc\"\r\n\
         Content-Description: OpenPGP encrypted message\r\n\
         Content-Disposition: inline; filename=\"encrypted.asc\"\r\n\r\n\
         {ciphertext}\r\n--encrypted-boundary--\r\n"
    )
}

/// `text` with CRLF line ends and no trailing line break.
pub(crate) fn crlf(text: &str) -> String {
    text.lines().collect::<Vec<_>>().join("\r\n")
}

/// `text` in lines of 76 characters, each after the first starting with `indent`.
pub(crate) fn fold(text: &str, indent: &str) -> String {
    text.as_bytes()
        .chunks(76)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<Vec<_>>()
        .join(&format!("\r\n{indent}"))
}
