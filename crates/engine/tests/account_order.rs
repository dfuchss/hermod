//! The order of the mail accounts: the order of the `[[account]]` entries of the accounts
//! file, changed one place at a time, kept by every other save of the file and shown by the
//! list the engine gives out.

use hermod_engine::fake::{FakeConnector, FakeServer, QRESYNC};
use hermod_engine::{
    AccountConfig, AccountId, Config, ConnectionSecurity, Engine, EngineSettings, Error,
    ImapServer, Incoming,
};
use hermod_protocol::MoveDirection::{Down, Up};
use std::path::PathBuf;
use tempfile::TempDir;

fn id(name: &str) -> AccountId {
    AccountId::new(name).expect("account id")
}

fn account(name: &str) -> AccountConfig {
    AccountConfig {
        id: id(name),
        incoming: Incoming::Imap(ImapServer {
            host: format!("imap.{name}.example.invalid"),
            port: 993,
            security: ConnectionSecurity::Tls,
            username: "ada".to_owned(),
        }),
        smtp: None,
        sender: None,
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
    }
}

struct Setup {
    directory: TempDir,
    engine: Engine<FakeConnector>,
}

impl Setup {
    /// An accounts file with the mail accounts `names`, in this order.
    fn new(names: &[&str]) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let config = Config {
            accounts: names.iter().map(|name| account(name)).collect(),
            ..Config::default()
        };
        let file = directory.path().join("accounts.toml");
        config.save(&file).expect("accounts file");
        let engine = Engine::from_config_file(
            &directory.path().join("data"),
            &file,
            FakeConnector(FakeServer::new(QRESYNC)),
            EngineSettings::default(),
        )
        .expect("open engine");
        Self { directory, engine }
    }

    fn file(&self) -> PathBuf {
        self.directory.path().join("accounts.toml")
    }

    /// The accounts in the list the engine gives out.
    fn listed(&self) -> Vec<String> {
        self.engine
            .accounts()
            .into_iter()
            .map(|account| account.id)
            .collect()
    }

    /// The accounts in the file.
    fn saved(&self) -> Vec<String> {
        Config::load(&self.file())
            .expect("accounts file")
            .accounts
            .into_iter()
            .map(|account| account.id.to_string())
            .collect()
    }
}

#[tokio::test]
async fn an_existing_file_keeps_its_order_and_an_account_moves_one_place() {
    let setup = Setup::new(&["work", "private", "club"]);
    assert_eq!(setup.listed(), ["work", "private", "club"]);

    setup
        .engine
        .move_account(&id("club"), Up)
        .await
        .expect("up");
    assert_eq!(setup.listed(), ["work", "club", "private"]);
    assert_eq!(setup.saved(), ["work", "club", "private"], "saved at once");

    setup
        .engine
        .move_account(&id("work"), Down)
        .await
        .expect("down");
    assert_eq!(setup.listed(), ["club", "work", "private"]);
    assert_eq!(setup.saved(), ["club", "work", "private"]);
    let text = std::fs::read_to_string(setup.file()).expect("file");
    assert!(
        text.find("club.example").expect("club") < text.find("work.example").expect("work"),
        "the entries are in that order in the file"
    );
}

#[tokio::test]
async fn at_the_ends_nothing_moves_and_an_unknown_account_is_refused() {
    let setup = Setup::new(&["work", "private"]);
    setup
        .engine
        .move_account(&id("work"), Up)
        .await
        .expect("first up");
    setup
        .engine
        .move_account(&id("private"), Down)
        .await
        .expect("last down");
    assert_eq!(setup.listed(), ["work", "private"]);
    let refused = setup.engine.move_account(&id("nobody"), Up).await;
    assert!(
        matches!(refused, Err(Error::UnknownAccount(_))),
        "{refused:?}"
    );
}

#[tokio::test]
async fn other_saves_of_the_file_keep_the_order() {
    // Never the real keychain: removing an account deletes its entry.
    keyring_core::set_default_store(keyring_core::mock::Store::new().expect("mock store"));
    let setup = Setup::new(&["work", "private", "club"]);
    setup
        .engine
        .move_account(&id("club"), Up)
        .await
        .expect("up");
    setup
        .engine
        .move_account(&id("club"), Up)
        .await
        .expect("up");
    assert_eq!(setup.listed(), ["club", "work", "private"]);

    // An edit of one account (its security settings, the narrow save) keeps the place.
    let mut edited = account("private");
    edited.sender = None;
    setup.engine.update_account(edited).await.expect("update");
    // A new account goes last, a removed one leaves the others as they are.
    setup
        .engine
        .add_account(account("extra"))
        .await
        .expect("add");
    assert_eq!(setup.saved(), ["club", "work", "private", "extra"]);
    setup
        .engine
        .remove_account(&id("work"))
        .await
        .expect("remove");
    assert_eq!(setup.saved(), ["club", "private", "extra"]);
    assert_eq!(setup.listed(), ["club", "private", "extra"]);

    // A new start reads the file as it is.
    let file = setup.file();
    let Setup { directory, engine } = setup;
    drop(engine);
    let reopened = Engine::from_config_file(
        &directory.path().join("data"),
        &file,
        FakeConnector(FakeServer::new(QRESYNC)),
        EngineSettings::default(),
    )
    .expect("reopen");
    let listed: Vec<String> = reopened.accounts().into_iter().map(|a| a.id).collect();
    assert_eq!(listed, ["club", "private", "extra"]);
}
