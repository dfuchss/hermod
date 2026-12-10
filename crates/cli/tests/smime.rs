//! `smime import`, `smime list` and `verify` with real gpgsm in a throwaway `GnuPG` home (never
//! the user's) and hermod-gpg's fictional test PKI. Skipped without gpgsm.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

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
    home: TempDir,
    gpgsm: PathBuf,
}

impl Setup {
    fn new() -> Option<Self> {
        let gpgsm = hermod_gpg::find_gpgsm(None, &hermod_gpg::SystemEnvironment)?;
        // Short path: gpg-agent's socket path must stay below ~104 bytes on macOS.
        let home = tempfile::Builder::new()
            .prefix("hc")
            .tempdir_in("/tmp")
            .expect("temporary GnuPG home");
        let pinentry = home.path().join("pinentry.sh");
        let script = "#!/bin/sh\necho 'OK ready'\nwhile read -r line; do\n  case \"$line\" in\n    \
                      GETPIN*) echo 'D hermod-test'; echo OK;;\n    BYE*) echo OK; exit 0;;\n    \
                      *) echo OK;;\n  esac\ndone\n";
        std::fs::write(&pinentry, script).expect("pinentry script");
        std::fs::set_permissions(&pinentry, std::fs::Permissions::from_mode(0o700))
            .expect("executable");
        let configuration = format!("pinentry-program {}\n", pinentry.display());
        std::fs::write(home.path().join("gpg-agent.conf"), configuration).expect("agent conf");
        Some(Self {
            directory: TempDir::new().expect("temp dir"),
            home,
            gpgsm,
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

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = Command::new(self.gpgsm.with_file_name("gpgconf"))
            .arg("--homedir")
            .arg(self.home.path())
            .args(["--kill", "all"])
            .status();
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
