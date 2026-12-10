//! The account lifecycle: the engine keeps the accounts file, and updating or removing an
//! account cleans up after it (stored mail, blobs, keyring entry).

use hermod_engine::fake::{FakeConnector, FakeServer, PLAIN_UIDPLUS};
use hermod_engine::{
    AccountConfig, AccountId, Config, ConnectionSecurity, ConnectionState, Engine, EngineEvent,
    EngineSettings, Error, ImapServer, Incoming, SendOptions, Sender, SmtpServer, secrets,
};
use hermod_mime::{Draft, Mailbox};
use std::path::Path;
use tempfile::TempDir;

fn work() -> AccountId {
    AccountId::new("work").expect("valid account id")
}

fn account(host: &str) -> AccountConfig {
    AccountConfig {
        id: work(),
        incoming: Incoming::Imap(ImapServer {
            host: host.to_owned(),
            port: 993,
            security: ConnectionSecurity::Tls,
            username: "me@example.org".to_owned(),
        }),
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        smtp: Some(SmtpServer {
            host: "smtp.example.org".to_owned(),
            port: 587,
            security: ConnectionSecurity::StartTls,
            username: "me@example.org".to_owned(),
        }),
        sender: Some(Sender {
            name: None,
            email: "me@example.org".to_owned(),
        }),
    }
}

fn mail(subject: &str) -> Vec<u8> {
    format!("From: a@example.org\r\nSubject: {subject}\r\n\r\nabout {subject}\r\n").into_bytes()
}

fn blob_count(data_dir: &Path) -> usize {
    let Ok(shards) = std::fs::read_dir(data_dir.join("blobs")) else {
        return 0;
    };
    shards
        .map(|shard| {
            std::fs::read_dir(shard.expect("test setup").path())
                .expect("test setup")
                .count()
        })
        .sum()
}

fn unsent() -> Draft {
    Draft {
        to: vec![Mailbox {
            name: None,
            email: "bob@example.org".to_owned(),
        }],
        subject: "unsent".to_owned(),
        body_markdown: "hello".to_owned(),
        ..Draft::default()
    }
}

struct Setup {
    directory: TempDir,
    server: FakeServer,
    engine: Engine<FakeConnector>,
}

impl Setup {
    /// An engine kept in step with `accounts.toml`, with the work account added and synced.
    async fn new() -> Self {
        let directory = TempDir::new().expect("test setup");
        let server = FakeServer::new(PLAIN_UIDPLUS);
        server.add_mailbox("Drafts");
        for subject in ["one", "two"] {
            server.deliver("INBOX", &mail(subject));
        }
        let engine = Engine::from_config_file(
            &directory.path().join("data"),
            &directory.path().join("accounts.toml"),
            FakeConnector(server.clone()),
            EngineSettings::default(),
        )
        .expect("test step");
        engine
            .add_account(account("imap.example.org"))
            .await
            .expect("test step");
        engine.sync(&work()).await.expect("test setup");
        Self {
            directory,
            server,
            engine,
        }
    }

    fn saved(&self) -> Config {
        Config::load(&self.directory.path().join("accounts.toml")).expect("test setup")
    }

    fn data_dir(&self) -> std::path::PathBuf {
        self.directory.path().join("data")
    }

    async fn inbox_count(&self) -> u64 {
        self.engine
            .mailboxes(&work())
            .await
            .expect("test step")
            .into_iter()
            .find(|mailbox| mailbox.name == "INBOX")
            .map_or(0, |inbox| inbox.message_count)
    }
}

#[tokio::test]
async fn added_and_updated_accounts_are_saved() {
    let setup = Setup::new().await;
    assert_eq!(setup.saved().accounts, [account("imap.example.org")]);

    let mut changed = account("imap.example.org");
    changed.sender = Some(Sender {
        name: Some("Me".to_owned()),
        email: "me@example.org".to_owned(),
    });
    setup
        .engine
        .update_account(changed.clone())
        .await
        .expect("test step");
    assert_eq!(setup.saved().accounts, [changed]);
    assert_eq!(setup.engine.config().accounts, setup.saved().accounts);
    // Same server and user: the stored mail stays, and the restarted actor syncs.
    assert_eq!(setup.inbox_count().await, 2);
    setup.engine.sync(&work()).await.expect("test step");

    let mut unknown = account("imap.example.org");
    unknown.id = AccountId::new("other").expect("test step");
    assert!(matches!(
        setup.engine.update_account(unknown).await,
        Err(Error::UnknownAccount(_))
    ));
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn pointing_an_account_at_another_server_starts_its_store_over() {
    let setup = Setup::new().await;
    setup.server.set_offline(true);
    setup
        .engine
        .update_account(account("other.example.org"))
        .await
        .expect("test step");
    assert_eq!(
        setup
            .engine
            .mailboxes(&work())
            .await
            .expect("test step")
            .len(),
        0
    );
    assert_eq!(blob_count(&setup.data_dir()), 0);
    setup.server.set_offline(false);
    setup.engine.sync(&work()).await.expect("test step");
    assert_eq!(setup.inbox_count().await, 2);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn removing_an_account_deletes_its_data_blobs_and_password() {
    keyring_core::set_default_store(keyring_core::mock::Store::new().expect("test step"));
    let setup = Setup::new().await;
    secrets::save_password(&work(), "secret").expect("test step");
    // Queued work and a draft are removed with it.
    setup.server.set_offline(true);
    let draft = unsent();
    setup
        .engine
        .send(&work(), draft.clone(), SendOptions::default())
        .await
        .expect("test step");
    setup
        .engine
        .save_draft(&work(), None, draft, SendOptions::default())
        .await
        .expect("test step");
    assert!(blob_count(&setup.data_dir()) >= 4);

    setup
        .engine
        .remove_account(&work())
        .await
        .expect("test step");

    assert_eq!(setup.saved().accounts, []);
    assert_eq!(blob_count(&setup.data_dir()), 0);
    assert_eq!(secrets::load_password(&work()).expect("test step"), None);
    assert!(matches!(
        setup.engine.mailboxes(&work()).await,
        Err(Error::UnknownAccount(_))
    ));
    assert!(matches!(
        setup.engine.remove_account(&work()).await,
        Err(Error::UnknownAccount(_))
    ));

    // Added again under the same id, it starts empty.
    setup.server.set_offline(false);
    setup
        .engine
        .add_account(account("imap.example.org"))
        .await
        .expect("test step");
    assert_eq!(
        setup
            .engine
            .pending_operations(&work())
            .await
            .expect("test step"),
        0
    );
    assert_eq!(
        setup.engine.drafts(&work()).await.expect("test step").len(),
        0
    );
    setup.engine.sync(&work()).await.expect("test step");
    assert_eq!(setup.inbox_count().await, 2);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn the_connection_state_is_reported() {
    let setup = Setup::new().await;
    setup.engine.shutdown().await;
    let mut events = setup.engine.subscribe();
    setup.server.set_offline(true);
    assert!(setup.engine.sync(&work()).await.is_err());
    setup.server.set_offline(false);
    setup.engine.sync(&work()).await.expect("test step");

    let mut states = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let EngineEvent::ConnectionChanged { state, .. } = event {
            states.push(state);
        }
    }
    assert_eq!(
        states,
        [
            ConnectionState::Connecting,
            ConnectionState::Offline,
            ConnectionState::Connecting,
            ConnectionState::Online
        ]
    );
    setup.engine.shutdown().await;
}
