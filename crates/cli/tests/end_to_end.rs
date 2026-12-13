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
    /// gpg and gpgsm run here, never in the user's `GnuPG` home.
    gnupg: hermod_gpg::testing::TestHome,
}

impl Setup {
    fn new() -> Self {
        Self {
            directory: TempDir::new().expect("temp dir"),
            server: FakeServer::new(QRESYNC),
            gnupg: hermod_gpg::testing::TestHome::new("he"),
        }
    }

    /// Runs `hermod-cli <arguments>` and returns its output.
    async fn run(&self, arguments: &[&str]) -> Result<String, CliError> {
        let data_dir = self.directory.path().join("data");
        self.run_in(Some(&data_dir), arguments).await
    }

    /// Runs `hermod-cli <arguments>` on `data_dir`, or without `--data-dir` if None.
    async fn run_in(
        &self,
        data_dir: Option<&std::path::Path>,
        arguments: &[&str],
    ) -> Result<String, CliError> {
        let config = self.directory.path().join("accounts.toml");
        let mut command_line = vec![
            "hermod-cli".to_owned(),
            "--config".to_owned(),
            config.display().to_string(),
            "--gnupg-home".to_owned(),
            self.gnupg.path().display().to_string(),
        ];
        if let Some(data_dir) = data_dir {
            command_line.extend(["--data-dir".to_owned(), data_dir.display().to_string()]);
        }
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

/// Without `--data-dir`, the CLI uses the data folder chosen in the app's Settings > Storage
/// (the location file next to the accounts file), as the app does.
#[tokio::test]
async fn the_data_folder_chosen_in_the_app_is_used() {
    use_mock_keyring();
    let setup = Setup::new();
    add_account(&setup).await;
    setup
        .server
        .deliver("INBOX", &mail("Moved along", "still here"));
    setup.run(&["sync"]).await.expect("sync");
    let chosen = setup.directory.path().join("data");
    hermod_engine::StorageLocation {
        data_dir: Some(chosen),
        previous: None,
    }
    .save(&setup.directory.path().join("accounts.toml"))
    .expect("location file");
    let listed = setup.run_in(None, &["list", "INBOX"]).await.expect("list");
    assert!(listed.contains("Moved along"), "{listed}");
}

/// The app keeps the accounts file and saves its own copy: an account the CLI wrote beside it
/// would be lost, so the CLI adds through the engine and fails while the store is in use.
#[tokio::test]
async fn no_account_is_added_while_another_hermod_runs() {
    use_mock_keyring();
    let setup = Setup::new();
    let running = hermod_engine::Engine::open(
        &setup.directory.path().join("data"),
        Vec::new(),
        FakeConnector(setup.server.clone()),
        hermod_engine::EngineSettings::default(),
    )
    .expect("the other Hermod");
    let add = [
        "account",
        "add",
        "work",
        "--host",
        "imap.example.org",
        "--username",
        "me",
    ];
    let error = setup.run(&add).await.expect_err("the store is in use");
    assert!(error.to_string().contains("in use"), "{error}");
    let dav = [
        "dav",
        "add",
        "cloud",
        "--url",
        "https://cloud.example.org",
        "--username",
        "ada",
    ];
    assert!(setup.run(&dav).await.is_err());
    assert!(!setup.directory.path().join("accounts.toml").exists());

    drop(running);
    setup.run(&add).await.expect("account add");
    assert!(
        setup
            .run(&["account", "list"])
            .await
            .unwrap()
            .contains("work")
    );
}

#[tokio::test]
async fn an_account_is_updated_and_removed_with_its_data_and_password() {
    use_mock_keyring();
    let setup = Setup::new();
    let add = [
        "account",
        "add",
        "leaving",
        "--host",
        "imap.example.org",
        "--username",
        "me",
    ];
    setup.run(&add).await.expect("account add");
    setup
        .server
        .deliver("INBOX", &mail("Kept", "until removed"));
    setup.run(&["sync"]).await.expect("sync");

    let updated = setup
        .run(&[
            "account",
            "update",
            "leaving",
            "--host",
            "imap.example.org",
            "--username",
            "me",
            "--port",
            "1993",
        ])
        .await
        .expect("account update");
    assert!(updated.contains("Updated account leaving."), "{updated}");
    let accounts = setup.run(&["account", "list"]).await.expect("account list");
    assert!(accounts.contains("me@imap.example.org:1993"), "{accounts}");
    let listed = setup.run(&["list", "INBOX"]).await.expect("list");
    assert!(
        listed.contains("Kept"),
        "same server: the mail stays\n{listed}"
    );

    let removed = setup
        .run(&["account", "remove", "leaving"])
        .await
        .expect("account remove");
    assert!(removed.contains("Removed account leaving"), "{removed}");
    let account = AccountId::new("leaving").expect("valid account id");
    assert_eq!(
        secrets::load_password(&account).expect("keyring read"),
        None
    );
    let accounts = setup.run(&["account", "list"]).await.expect("account list");
    assert!(!accounts.contains("leaving"), "{accounts}");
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

#[test]
fn dav_default_clear_takes_a_kind_only() {
    for refused in [
        &["dav", "default", "--clear"][..],
        &[
            "dav",
            "default",
            "Rowing club",
            "--clear",
            "--kind",
            "calendar",
        ],
        &[
            "dav",
            "default",
            "--clear",
            "--kind",
            "calendar",
            "--account",
            "cloud",
        ],
        &["dav", "default"],
    ] {
        let line = [&["hermod-cli"][..], refused].concat();
        assert!(Cli::try_parse_from(line).is_err(), "{refused:?}");
    }
    let line = [
        "hermod-cli",
        "dav",
        "default",
        "--clear",
        "--kind",
        "address-book",
    ];
    assert!(Cli::try_parse_from(line).is_ok());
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
async fn a_dav_account_syncs_and_its_contacts_are_searched_and_suggested() {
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
        .run(&["dav", "add", "cloud", "--url", &url, "--username", "ada"])
        .await
        .expect("dav add");
    assert!(added.contains("Added DAV account cloud."), "{added}");
    let config = std::fs::read_to_string(setup.directory.path().join("accounts.toml")).unwrap();
    assert!(config.contains("[[dav]]"), "{config}");
    assert!(!config.contains("secret"), "{config}");

    let synced = setup.run(&["dav", "sync"]).await.expect("sync");
    assert!(
        synced.contains("cloud: Contacts: 1 new or changed, 0 removed, 0 unreadable"),
        "{synced}"
    );
    let listed = setup.run(&["dav", "list"]).await.expect("list");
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
        .run(&["dav", "sync", "--account", "cloud"])
        .await
        .expect("sync");
    assert!(
        resynced.contains("0 new or changed, 0 removed"),
        "{resynced}"
    );
}

/// What `contacts search kirsten` prints.
async fn coach(setup: &Setup) -> String {
    setup
        .run(&["contacts", "search", "kirsten"])
        .await
        .expect("search")
}

/// A DAV account `cloud` with the address book "Rowing club" (the coach), synced; returns the
/// server and the address book's URL.
async fn with_club(setup: &Setup) -> (FakeDavServer, String) {
    use_mock_keyring();
    let dav = FakeDavServer::start("ada", "secret").await;
    let club = dav.add_address_book("club", "Rowing club");
    dav.put(
        &club,
        "coach.vcf",
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:coach\r\nFN:Kirsten Holm\r\n\
         EMAIL:coach@club.example.invalid\r\nEND:VCARD\r\n",
    );
    let url = dav.url();
    setup
        .run(&["dav", "add", "cloud", "--url", &url, "--username", "ada"])
        .await
        .expect("dav add");
    setup.run(&["dav", "sync"]).await.expect("sync");
    (dav, club)
}

#[tokio::test]
async fn an_address_book_is_switched_off_and_on_by_name_or_url() {
    let setup = Setup::new();
    let (_dav, club) = with_club(&setup).await;
    let listed = setup
        .run(&["dav", "collections"])
        .await
        .expect("collections");
    assert!(
        listed.contains(&format!("[x] address book\tRowing club\t{club}")),
        "{listed}"
    );
    assert!(listed.contains("[x] calendar\tPersonal\t"), "{listed}");
    assert!(coach(&setup).await.contains("coach@club.example.invalid"));

    let off = setup
        .run(&["dav", "disable", "rowing club"])
        .await
        .expect("disable");
    assert!(off.contains("Rowing club is no longer synced"), "{off}");
    assert_eq!(coach(&setup).await.trim(), "");
    let listed = setup
        .run(&["dav", "collections"])
        .await
        .expect("collections");
    assert!(
        listed.contains(&format!(
            "[ ] address book\tRowing club (not synced)\t{club}"
        )),
        "{listed}"
    );
    let config = std::fs::read_to_string(setup.directory.path().join("accounts.toml")).unwrap();
    assert!(
        config.contains(&format!(
            "unsynced_address_books = [\"{}\"]",
            hermod_engine::collection_key(&club)
        )),
        "{config}"
    );

    let on = setup
        .run(&["dav", "enable", &club, "--account", "cloud"])
        .await
        .expect("enable");
    assert!(on.contains("Syncing Rowing club again."), "{on}");
    assert!(coach(&setup).await.contains("coach@club.example.invalid"));

    let unknown = setup
        .run(&["dav", "disable", "nowhere"])
        .await
        .unwrap_err()
        .to_string();
    assert!(unknown.contains("dav collections"), "{unknown}");
}

#[tokio::test]
async fn the_default_address_book_is_chosen_and_cleared() {
    let setup = Setup::new();
    let (_dav, club) = with_club(&setup).await;
    let chosen = setup
        .run(&["dav", "default", "Rowing club"])
        .await
        .expect("default");
    assert!(
        chosen.contains("New contacts go to Rowing club."),
        "{chosen}"
    );
    let listed = setup
        .run(&["dav", "collections"])
        .await
        .expect("collections");
    assert!(
        listed.contains(&format!("[x] address book\tRowing club (default)\t{club}")),
        "{listed}"
    );
    let off_default = setup
        .run(&["dav", "disable", "Rowing club"])
        .await
        .expect("disable");
    assert!(off_default.contains("no longer synced"), "{off_default}");
    // Off, it is no default; it cannot become one until it is on again.
    let listed = setup
        .run(&["dav", "collections"])
        .await
        .expect("collections");
    assert!(!listed.contains("(default)"), "{listed}");
    let refused = setup
        .run(&["dav", "default", "Rowing club"])
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("not synced"), "{refused}");
    let cleared = setup
        .run(&["dav", "default", "--clear", "--kind", "address-book"])
        .await
        .expect("clear");
    assert!(cleared.contains("No default address book"), "{cleared}");
    let config = std::fs::read_to_string(setup.directory.path().join("accounts.toml")).unwrap();
    assert!(!config.contains("default_address_book"), "{config}");
}

/// [`with_club`], with a calendar called "Rowing club" too and a second account `other` on
/// the same server.
async fn with_two_accounts(setup: &Setup) -> (FakeDavServer, String) {
    let (dav, club) = with_club(setup).await;
    dav.add_calendar("rowing", "Rowing club", None, &["VEVENT"]);
    let url = dav.url();
    setup
        .run(&["dav", "add", "other", "--url", &url, "--username", "ada"])
        .await
        .expect("dav add");
    setup.run(&["dav", "sync"]).await.expect("sync");
    (dav, club)
}

#[tokio::test]
async fn a_collection_is_found_on_any_account_unless_several_have_it() {
    let setup = Setup::new();
    let (_dav, club) = with_two_accounts(&setup).await;

    // Both accounts list the same address book, and there is a calendar of that name.
    let error = setup
        .run(&["dav", "default", "Rowing club"])
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("several"), "{error}");
    assert!(
        error.contains(&format!("cloud\taddress book\t{club}")),
        "{error}"
    );
    assert!(
        error.contains(&format!("other\taddress book\t{club}")),
        "{error}"
    );
    assert!(error.contains("other\tcalendar\t"), "{error}");
    // Its URL (any spelling) is still on both accounts.
    let error = setup
        .run(&["dav", "default", club.trim_end_matches('/')])
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("several"), "{error}");
}

#[tokio::test]
async fn account_and_kind_pick_one_and_clear_clears_every_account() {
    let setup = Setup::new();
    let (_dav, _club) = with_two_accounts(&setup).await;
    let chosen = setup
        .run(&[
            "dav",
            "default",
            "rowing CLUB",
            "--account",
            "other",
            "--kind",
            "address-book",
        ])
        .await
        .expect("default");
    assert!(
        chosen.contains("New contacts go to Rowing club."),
        "{chosen}"
    );
    let calendar = setup
        .run(&[
            "dav",
            "default",
            "Rowing club",
            "--account",
            "cloud",
            "--kind",
            "calendar",
        ])
        .await
        .expect("default");
    assert!(
        calendar.contains("New events go to Rowing club."),
        "{calendar}"
    );

    // --clear takes a kind only and clears it on every account.
    let config = || std::fs::read_to_string(setup.directory.path().join("accounts.toml")).unwrap();
    assert!(config().contains("default_address_book"), "{}", config());
    setup
        .run(&["dav", "default", "--clear", "--kind", "address-book"])
        .await
        .expect("clear");
    assert!(!config().contains("default_address_book"), "{}", config());
    assert!(config().contains("default_calendar"), "{}", config());
}

#[tokio::test]
async fn dav_commands_name_unknown_accounts() {
    let setup = Setup::new();
    let error = setup.run(&["dav", "sync"]).await.unwrap_err().to_string();
    assert!(error.contains("dav add"), "{error}");
    let error = setup
        .run(&["dav", "sync", "--account", "nope"])
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("no DAV account nope"), "{error}");
}

#[tokio::test]
async fn a_dav_account_needs_an_https_url() {
    use_mock_keyring();
    let setup = Setup::new();
    setup
        .run(&[
            "dav",
            "add",
            "plain",
            "--url",
            "http://cloud.example.invalid/",
            "--username",
            "ada",
        ])
        .await
        .expect("dav add");
    let error = setup.run(&["dav", "sync"]).await.unwrap_err().to_string();
    assert!(error.contains("https://"), "{error}");
}

/// Gives the last mail account a sender and an SMTP server (the CLI's `account add` does not).
fn make_sending(setup: &Setup) {
    let path = setup.directory.path().join("accounts.toml");
    let mut config = std::fs::read_to_string(&path).expect("accounts file");
    config.push_str(
        "\n[account.sender]\nemail = \"me@example.org\"\n\n[account.smtp]\n\
         host = \"smtp.example.org\"\nport = 587\nsecurity = \"starttls\"\nusername = \"me\"\n",
    );
    std::fs::write(&path, config).expect("write accounts file");
}

/// An invitation for 10 March next year, 10:00 UTC, from Olga to me.
fn invitation_mail(year: &str) -> Vec<u8> {
    format!(
        "From: Olga <olga@example.org>\r\nTo: me@example.org\r\nSubject: Invitation: Planning\r\n\
         MIME-Version: 1.0\r\nContent-Type: text/calendar; method=REQUEST; charset=utf-8\r\n\r\n\
         BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Org//EN\r\nMETHOD:REQUEST\r\n\
         BEGIN:VEVENT\r\nUID:planning-cli\r\nSEQUENCE:1\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART:{year}0310T100000Z\r\nDTEND:{year}0310T110000Z\r\nSUMMARY:Planning\r\n\
         ORGANIZER;CN=Olga:mailto:olga@example.org\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:me@example.org\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
    .into_bytes()
}

/// A sending mail account with an invitation in INBOX and a DAV account whose calendar has an
/// event the same morning; both synced. Returns the DAV server and the year of the events.
async fn with_calendar_and_invitation(setup: &Setup) -> (FakeDavServer, String) {
    add_account(setup).await;
    make_sending(setup);
    let dav = FakeDavServer::start("ada", "secret").await;
    let url = dav.url();
    setup
        .run(&[
            "dav",
            "add",
            "cloud",
            "--url",
            &url,
            "--username",
            "ada",
            "--no-contacts",
        ])
        .await
        .expect("dav add");
    let this_year: i32 = jiff::Timestamp::now()
        .strftime("%Y")
        .to_string()
        .parse()
        .expect("year");
    // Next year: inside the expansion window whenever the test runs.
    let year = (this_year + 1).to_string();
    dav.put(
        &dav.calendar("personal"),
        "gym.ics",
        &format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:gym\r\n\
             DTSTART:{year}0310T073000Z\r\nDTEND:{year}0310T083000Z\r\nSUMMARY:Gym\r\n\
             LOCATION:Hall\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        ),
    );
    setup.server.deliver("INBOX", &invitation_mail(&year));
    setup.run(&["sync"]).await.expect("mail sync");
    let synced = setup.run(&["dav", "sync"]).await.expect("dav sync");
    assert!(
        synced.contains("cloud: Personal: 1 new or changed"),
        "{synced}"
    );
    let listed = setup.run(&["calendar", "list"]).await.expect("list");
    assert!(listed.contains("Personal (cloud, 1 events)"), "{listed}");

    (dav, year)
}

#[tokio::test]
async fn the_agenda_is_listed_and_an_invitation_in_mail_is_answered() {
    use_mock_keyring();
    let setup = Setup::new();
    let (_dav, year) = with_calendar_and_invitation(&setup).await;
    let day = format!("{year}-03-10");
    let agenda = setup
        .run(&["calendar", "agenda", "--from", &day, "--days", "1"])
        .await
        .expect("agenda");
    assert!(
        agenda.contains("07:30-08:30  Gym @ Hall (Personal)"),
        "{agenda}"
    );

    let inbox = setup.run(&["list", "INBOX"]).await.expect("list");
    let id = first_id(&inbox);
    let shown = setup
        .run(&["calendar", "invitation", &id])
        .await
        .expect("invitation");
    assert!(shown.contains("Invitation: Planning"), "{shown}");
    assert!(
        shown.contains("Organizer: Olga <olga@example.org>"),
        "{shown}"
    );
    assert!(
        shown.contains("You: me@example.org (not answered)"),
        "{shown}"
    );
    assert!(shown.contains("Not in your calendars."), "{shown}");
    assert!(!shown.contains("Warning"), "{shown}");

    let answered = setup
        .run(&["calendar", "respond", &id, "accept"])
        .await
        .expect("respond");
    assert!(answered.contains("Answered"), "{answered}");
    setup.run(&["sync"]).await.expect("send");
    let sent = setup.server.sent_mail();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].recipients, ["olga@example.org"]);
    assert!(sent[0].raw.contains("METHOD:REPLY"), "{}", sent[0].raw);
    let agenda = setup
        .run(&["calendar", "agenda", "--from", &day, "--days", "1"])
        .await
        .expect("agenda");
    assert!(
        agenda.contains("10:00-11:00  Planning (Personal)"),
        "{agenda}"
    );
}
