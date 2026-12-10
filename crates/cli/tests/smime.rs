//! `smime import`, `smime list` and `verify` with real gpgsm in a throwaway `GnuPG` home (never
//! the user's) and hermod-gpg's fictional test PKI. Skipped without gpgsm.
#![cfg(unix)]

use std::path::{Path, PathBuf};

use clap::Parser;
use hermod_cli::{Cli, Console, run};
use hermod_engine::fake::{FakeConnector, FakeServer, QRESYNC};
use tempfile::TempDir;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../gpg/tests/fixtures/smime")
        .join(name)
}

struct Setup {
    directory: TempDir,
    home: hermod_gpg::testing::TestHome,
}

impl Setup {
    fn new() -> Option<Self> {
        hermod_gpg::find_gpgsm(None, &hermod_gpg::SystemEnvironment)?;
        let home = hermod_gpg::testing::TestHome::answering("hc", "hermod-test");
        Some(Self {
            directory: TempDir::new().expect("temp dir"),
            home,
        })
    }

    async fn run(&self, arguments: &[&str]) -> String {
        let mut command_line: Vec<String> = vec!["hermod-cli".to_owned()];
        let directory = self.directory.path();
        let home = self.home.path();
        for (flag, path) in [
            ("--config", directory.join("accounts.toml")),
            ("--data-dir", directory.join("data")),
            ("--gnupg-home", home.to_path_buf()),
        ] {
            command_line.push(flag.to_owned());
            command_line.push(path.display().to_string());
        }
        command_line.extend(arguments.iter().map(|argument| (*argument).to_owned()));
        let cli = Cli::try_parse_from(command_line).expect("valid command line");
        let mut output = Vec::new();
        let mut console = Console {
            out: &mut output,
            prompt_password: &|_prompt| Ok("secret".to_owned()),
        };
        run(cli, FakeConnector(FakeServer::new(QRESYNC)), &mut console)
            .await
            .expect("command succeeds");
        String::from_utf8(output).expect("UTF-8 output")
    }
}

fn path(name: &str) -> String {
    fixture(name).display().to_string()
}

#[tokio::test]
async fn imports_lists_and_verifies() {
    let Some(setup) = Setup::new() else {
        return;
    };
    let root = setup.run(&["smime", "import", &path("root.pem")]).await;
    let fingerprint = root
        .strip_prefix("imported ")
        .and_then(|rest| rest.lines().next())
        .expect("root fingerprint")
        .to_owned();
    // The user trusts the root (gpgsm's trustlist).
    std::fs::write(
        setup.home.path().join("trustlist.txt"),
        format!("{fingerprint} S\n"),
    )
    .expect("trustlist");
    setup
        .run(&["smime", "import", &path("intermediate.pem")])
        .await;
    let own = setup
        .run(&["smime", "import", "--pkcs12", &path("owner.p12")])
        .await;
    assert!(own.contains("imported"), "{own}");
    let listed = setup.run(&["smime", "list", "--secret"]).await;
    assert!(listed.contains("owner@example.invalid"), "{listed}");
    assert!(listed.contains("\tvalid\t"), "{listed}");
    assert!(listed.contains("[own]"), "{listed}");

    let verified = setup.run(&["verify", &path("alice-signed.eml")]).await;
    assert!(
        verified.contains("[S/MIME verified signature by alice@example.invalid"),
        "{verified}"
    );
    assert!(
        verified.contains("chain: issued by a CA you trust"),
        "{verified}"
    );
    assert!(
        verified.contains("revocation: not checked (offline)"),
        "{verified}"
    );

    let untrusted = setup.run(&["verify", &path("untrusted-ca.eml")]).await;
    assert!(
        untrusted.contains("[S/MIME signature with a warning"),
        "{untrusted}"
    );
    assert!(
        untrusted.contains("chain: not issued by a CA you trust"),
        "{untrusted}"
    );

    // Encrypted to the owner: the passphrase is never asked for here.
    let encrypted = setup.run(&["verify", &path("openssl-enveloped.eml")]).await;
    assert!(encrypted.contains("[S/MIME encrypted"), "{encrypted}");
}
