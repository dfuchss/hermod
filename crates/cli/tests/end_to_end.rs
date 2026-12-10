//! The CLI commands end to end against the in-memory fake server: each `run` opens the engine
//! anew, like separate invocations of the binary.

use clap::Parser;
use hermod_cli::{Cli, CliError, Console, run};
use hermod_engine::fake::{FakeConnector, FakeDavServer, FakeServer, QRESYNC};
use hermod_engine::{AccountId, secrets};
use tempfile::TempDir;

struct Setup {
    directory: TempDir,
    server: FakeServer,
}

impl Setup {
    fn new() -> Self {
        Self {
            directory: TempDir::new().expect("temp dir"),
            server: FakeServer::new(QRESYNC),
        }
    }

    /// Runs `hermod-cli <arguments>` and returns its output.
    async fn run(&self, arguments: &[&str]) -> Result<String, CliError> {
        let config = self.directory.path().join("accounts.toml");
        let data_dir = self.directory.path().join("data");
        let mut command_line = vec![
            "hermod-cli".to_owned(),
            "--config".to_owned(),
            config.display().to_string(),
            "--data-dir".to_owned(),
            data_dir.display().to_string(),
        ];
        command_line.extend(arguments.iter().map(|argument| (*argument).to_owned()));
        let cli = Cli::try_parse_from(command_line).expect("valid command line");
        let mut output = Vec::new();
        let mut console = Console {
            out: &mut output,
            prompt_password: &|_prompt| Ok("secret".to_owned()),
        };
        run(cli, FakeConnector(self.server.clone()), &mut console).await?;
        Ok(String::from_utf8(output).expect("UTF-8 output"))
    }
}

fn mail(subject: &str, body: &str) -> Vec<u8> {
    format!(
        "From: Alice <alice@example.org>\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
         Date: Mon, 7 Dec 2026 10:00:00 +0000\r\n\r\n{body}\r\n"
    )
    .into_bytes()
}

/// The message id at the start of the first output line.
fn first_id(listing: &str) -> String {
    listing
        .split_whitespace()
        .next()
        .expect("a listed message")
        .to_owned()
}

async fn add_account(setup: &Setup) {
    let added = setup
        .run(&[
            "account",
            "add",
            "work",
            "--host",
            "imap.example.org",
            "--username",
            "me",
        ])
        .await
        .expect("account add");
    assert!(
        added.contains("Password stored in the OS keyring."),
        "{added}"
    );
    let account = AccountId::new("work").expect("valid account id");
    let stored = secrets::load_password(&account).expect("keyring read");
    assert_eq!(stored.as_deref(), Some("secret"));
    let accounts = setup.run(&["account", "list"]).await.expect("account list");
    assert!(
        accounts.contains("work\tme@imap.example.org:993"),
        "{accounts}"
    );
}

async fn sync_and_read_offline(setup: &Setup) {
    setup
        .server
        .deliver("INBOX", &mail("Budget 2027", "numbers inside"));
    setup.server.deliver("INBOX", &mail("Lunch", "pizza?"));
    let synced = setup.run(&["sync"]).await.expect("sync");
    assert!(
        synced.contains("work: INBOX: 2 new, 0 flag changes, 0 removed"),
        "{synced}"
    );

    // A later invocation reads from the store without the server.
    let listed = setup.run(&["list", "INBOX"]).await.expect("list");
    assert_eq!(listed.lines().count(), 2, "{listed}");
    assert!(
        listed.contains("Budget 2027") && listed.contains("Lunch"),
        "{listed}"
    );
    assert!(
        listed.contains("2026-12-07 10:00  N  Alice <alice@example.org>"),
        "{listed}"
    );

    let found = setup.run(&["search", "budget"]).await.expect("search");
    assert_eq!(found.lines().count(), 1, "{found}");
    let shown = setup.run(&["show", &first_id(&found)]).await.expect("show");
    assert!(shown.contains("Subject: Budget 2027"), "{shown}");
    assert!(shown.contains("numbers inside"), "{shown}");

    let resynced = setup
        .run(&["sync", "--account", "work"])
        .await
        .expect("sync");
    assert!(
        resynced.contains("INBOX: 0 new, 0 flag changes, 0 removed"),
        "{resynced}"
    );
    assert_eq!(
        setup.server.downloaded_messages(),
        2,
        "nothing downloaded twice"
    );
}

async fn survive_uidvalidity_reset(setup: &Setup) {
    setup.server.renumber("INBOX", 42);
    let reset = setup.run(&["sync"]).await.expect("sync");
    assert!(reset.contains("INBOX: 2 new"), "{reset}");
    assert!(reset.contains("UIDVALIDITY changed"), "{reset}");
    let listed = setup.run(&["list", "INBOX"]).await.expect("list");
    assert_eq!(listed.lines().count(), 2, "{listed}");
    let found = setup.run(&["search", "budget"]).await.expect("search");
    assert_eq!(found.lines().count(), 1, "{found}");
}

/// Installs keyring-core's mock store once: tests run in parallel and must neither replace
/// each other's store nor reach the real keyring.
fn use_mock_keyring() {
    static MOCK: std::sync::Once = std::sync::Once::new();
    MOCK.call_once(|| {
        keyring_core::set_default_store(keyring_core::mock::Store::new().expect("mock keyring"));
    });
}

#[tokio::test]
async fn add_sync_read_offline_search_and_reset() {
    use_mock_keyring();
    let setup = Setup::new();
    add_account(&setup).await;
    sync_and_read_offline(&setup).await;
    survive_uidvalidity_reset(&setup).await;
}

#[tokio::test]
async fn commands_without_accounts_explain_what_to_do() {
    let setup = Setup::new();
    let error = setup.run(&["sync"]).await.unwrap_err().to_string();
    assert!(error.contains("account add"), "{error}");
    let error = setup.run(&["list", "INBOX"]).await.unwrap_err().to_string();
    assert!(error.contains("account add"), "{error}");
}

#[tokio::test]
async fn pop3_account_downloads_into_its_local_inbox() {
    use_mock_keyring();
    let setup = Setup::new();
    let added = setup
        .run(&[
            "account",
            "add",
            "home",
            "--pop3",
            "--host",
            "pop.example.org",
            "--username",
            "me",
            "--delete-after-days",
            "30",
        ])
        .await
        .expect("account add");
    assert!(added.contains("Added account home."), "{added}");
    let accounts = setup.run(&["account", "list"]).await.expect("account list");
    assert!(
        accounts.contains("home\tme@pop.example.org:995 (POP3, Tls)"),
        "{accounts}"
    );
    let config = std::fs::read_to_string(setup.directory.path().join("accounts.toml")).unwrap();
    assert!(config.contains("[account.pop3]"), "{config}");
    assert!(config.contains("delete_after_days = 30"), "{config}");

    setup.server.pop().deliver(&mail("Postcard", "greetings"));
    let synced = setup.run(&["sync"]).await.expect("sync");
    assert!(synced.contains("home: INBOX: 1 new"), "{synced}");
    let synced = setup.run(&["sync"]).await.expect("sync");
    assert!(synced.contains("home: INBOX: 0 new"), "{synced}");
    let listed = setup.run(&["list", "INBOX"]).await.expect("list");
    assert!(listed.contains("Postcard"), "{listed}");
    assert_eq!(setup.server.pop().uidls().len(), 1, "left on the server");
}

#[tokio::test]
async fn pop3_options_need_pop3() {
    let parsed = Cli::try_parse_from([
        "hermod-cli",
        "account",
        "add",
        "work",
        "--host",
        "imap.example.org",
        "--username",
        "me",
        "--delete-from-server",
    ]);
    assert!(parsed.is_err());
}

#[tokio::test]
async fn pop3_deletion_after_zero_days_is_refused() {
    let parsed = Cli::try_parse_from([
        "hermod-cli",
        "account",
        "add",
        "home",
        "--pop3",
        "--host",
        "pop.example.org",
        "--username",
        "me",
        "--delete-after-days",
        "0",
    ]);
    assert!(parsed.is_err());
}

#[tokio::test]
async fn contacts_account_syncs_and_its_contacts_are_searched_and_suggested() {
    use_mock_keyring();
    let setup = Setup::new();
    let dav = FakeDavServer::start("ada", "secret").await;
    let book = "/remote.php/dav/addressbooks/users/ada/contacts/";
    dav.put(
        book,
        "ada.vcf",
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:ada\r\nFN:Ada Lovelace\r\n\
         EMAIL:ada@analytical.example.invalid\r\nEND:VCARD\r\n",
    );
    let url = dav.url();
    let added = setup
        .run(&[
            "contacts",
            "add",
            "cloud",
            "--url",
            &url,
            "--username",
            "ada",
        ])
        .await
        .expect("contacts add");
    assert!(added.contains("Added contacts account cloud."), "{added}");
    let config = std::fs::read_to_string(setup.directory.path().join("accounts.toml")).unwrap();
    assert!(config.contains("[contacts.carddav]"), "{config}");
    assert!(!config.contains("secret"), "{config}");

    let synced = setup.run(&["contacts", "sync"]).await.expect("sync");
    assert!(
        synced.contains("cloud: Contacts: 1 new or changed, 0 removed, 0 unreadable"),
        "{synced}"
    );
    let listed = setup.run(&["contacts", "list"]).await.expect("list");
    assert!(listed.contains("Contacts (1 contacts)"), "{listed}");
    let found = setup
        .run(&["contacts", "search", "lovel"])
        .await
        .expect("search");
    assert_eq!(
        found.trim(),
        "Ada Lovelace <ada@analytical.example.invalid>\t(contact)"
    );
    let suggested = setup
        .run(&["contacts", "suggest", "ana"])
        .await
        .expect("suggest");
    assert!(
        suggested.contains("ada@analytical.example.invalid"),
        "{suggested}"
    );

    let resynced = setup
        .run(&["contacts", "sync", "--account", "cloud"])
        .await
        .expect("sync");
    assert!(
        resynced.contains("0 new or changed, 0 removed"),
        "{resynced}"
    );
}

#[tokio::test]
async fn contacts_commands_name_unknown_accounts() {
    let setup = Setup::new();
    let error = setup
        .run(&["contacts", "sync"])
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("contacts add"), "{error}");
    let error = setup
        .run(&["contacts", "sync", "--account", "nope"])
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("no contacts account nope"), "{error}");
}

#[tokio::test]
async fn a_contacts_account_needs_an_https_url() {
    use_mock_keyring();
    let setup = Setup::new();
    setup
        .run(&[
            "contacts",
            "add",
            "plain",
            "--url",
            "http://cloud.example.invalid/",
            "--username",
            "ada",
        ])
        .await
        .expect("contacts add");
    let error = setup
        .run(&["contacts", "sync"])
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("https://"), "{error}");
}
