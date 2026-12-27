//! The account lifecycle: the engine keeps the accounts file, and updating or removing an
//! account cleans up after it (stored mail, blobs, keyring entry).

use hermod_engine::fake::{FakeConnector, FakeServer, PLAIN_UIDPLUS};
use hermod_engine::{
    AccountConfig, AccountId, Config, ConnectionSecurity, ConnectionState, Engine, EngineEvent,
    EngineSettings, Error, ImapServer, Incoming, PasswordSource, PopServer, SendOptions, Sender,
    SmtpServer, secrets,
};
use hermod_mime::{Draft, Mailbox};
use hermod_protocol::{LoginServer, RemovalProgress, RemovalStep};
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
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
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

    /// Queues mail and saves a draft (both exist nowhere else yet) and queues a change of the
    /// server's mail; returns the draft.
    async fn queue_local_work(&self) -> i64 {
        self.engine
            .send(&work(), unsent(), SendOptions::default())
            .await
            .expect("test step");
        let draft = self
            .engine
            .save_draft(&work(), None, unsent(), SendOptions::default())
            .await
            .expect("test step");
        let inbox = self
            .engine
            .mailbox_named(&work(), "INBOX")
            .await
            .expect("test step");
        let first = self.engine.messages(inbox, 0, 1).await.expect("test step")[0].id;
        self.engine
            .set_flag(hermod_engine::MessageId(first), "\\Flagged", true)
            .await
            .expect("test step");
        draft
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
    let draft = setup.queue_local_work().await;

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
    // The old server's mail is gone with the change queued for it; the outgoing mail and the
    // draft (with its queued save) stay, and so do their blobs.
    assert_eq!(blob_count(&setup.data_dir()), 2);
    assert_eq!(
        setup
            .engine
            .pending_operations(&work())
            .await
            .expect("test step"),
        2
    );
    assert_eq!(
        setup
            .engine
            .draft(draft)
            .await
            .expect("test step")
            .draft
            .subject,
        "unsent"
    );

    setup.server.set_offline(false);
    setup.engine.sync(&work()).await.expect("test step");
    assert_eq!(setup.inbox_count().await, 2);
    assert_eq!(setup.server.sent_mail().len(), 1);
    assert_eq!(setup.server.uids("Drafts").len(), 1);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn the_protocol_of_an_account_cannot_change() {
    let setup = Setup::new().await;
    let mut pop = account("imap.example.org");
    pop.incoming = Incoming::Pop3(hermod_engine::PopServer {
        host: "pop.example.org".to_owned(),
        port: 995,
        security: ConnectionSecurity::Tls,
        username: "me@example.org".to_owned(),
        leave_on_server: true,
        delete_after_days: None,
        delete_when_deleted_locally: false,
    });
    assert!(matches!(
        setup.engine.update_account(pop).await,
        Err(Error::NotPopAccount(_))
    ));
    assert_eq!(setup.saved().accounts, [account("imap.example.org")]);
    assert_eq!(setup.inbox_count().await, 2);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn removing_an_account_reports_its_progress_and_keeps_shared_blobs() {
    keyring_core::set_default_store(keyring_core::mock::Store::new().expect("test step"));
    let setup = Setup::new().await;
    // Another account holds the same two messages (so the same blobs).
    let mut home = account("imap.example.org");
    home.id = AccountId::new("home").expect("test step");
    setup
        .engine
        .add_account(home.clone())
        .await
        .expect("test step");
    setup.engine.sync(&home.id).await.expect("test step");
    // A third message only the work account has.
    setup.server.deliver("INBOX", &mail("three"));
    setup.engine.sync(&work()).await.expect("test step");
    assert_eq!(blob_count(&setup.data_dir()), 3);

    let steps = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&steps);
    setup
        .engine
        .remove_account_with_progress(&work(), move |progress| {
            seen.lock().expect("test step").push(progress);
        })
        .await
        .expect("test step");

    let steps = steps.lock().expect("test step").clone();
    let step = |step, done, total| RemovalProgress { step, done, total };
    assert_eq!(
        steps,
        [
            step(RemovalStep::Messages, 0, 3),
            step(RemovalStep::Messages, 3, 3),
            step(RemovalStep::Records, 0, 0),
            step(RemovalStep::Blobs, 0, 1),
            step(RemovalStep::Blobs, 1, 1),
            step(RemovalStep::Password, 0, 0),
        ]
    );
    assert_eq!(blob_count(&setup.data_dir()), 2);
    let inbox = setup
        .engine
        .mailbox_named(&home.id, "INBOX")
        .await
        .expect("test step");
    let kept = setup
        .engine
        .messages(inbox, 0, 10)
        .await
        .expect("test step");
    assert_eq!(kept.len(), 2);
    assert!(matches!(
        setup.engine.mailboxes(&work()).await,
        Err(Error::UnknownAccount(_))
    ));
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
    // A UI that starts now reads the state the events reported.
    let current = setup.engine.connection_states().await;
    assert_eq!(
        current.get("work"),
        Some(&ConnectionState::Online),
        "{current:?}"
    );
    setup.engine.shutdown().await;
}

/// The servers [`Engine::check_login`] asked, after a check with `password`.
async fn checked(setup: &Setup, account: &AccountConfig, password: &str) -> CheckOutcome {
    let before = setup.server.checked_logins().len();
    let result = setup.engine.check_login(account, password).await;
    let asked = setup.server.checked_logins().split_off(before);
    (
        result.map_err(|failure| (failure.server, failure.refused)),
        asked,
    )
}

/// What a check said (a failure's server and whether it refused) and the servers it asked.
type CheckOutcome = (Result<(), (LoginServer, bool)>, Vec<LoginServer>);

#[tokio::test]
async fn the_login_of_a_new_account_is_checked_on_both_servers() {
    use LoginServer::{Incoming, Sending};
    let setup = Setup::new().await;
    let mut new = account("imap.example.org");
    new.id = AccountId::new("new").expect("test setup");
    setup.server.require_imap_password("secret");
    setup.server.require_smtp_password("secret");

    let both = vec![Incoming, Sending];
    assert_eq!(
        checked(&setup, &new, "secret").await,
        (Ok(()), both.clone())
    );
    // Refused by the first server, a password is not tried on the second.
    assert_eq!(
        checked(&setup, &new, "typo").await,
        (Err((Incoming, true)), vec![Incoming])
    );
    setup.server.require_smtp_password("another");
    assert_eq!(
        checked(&setup, &new, "secret").await,
        (Err((Sending, true)), both)
    );
    // An account that only reads mail has no second server.
    new.smtp = None;
    assert_eq!(
        checked(&setup, &new, "secret").await,
        (Ok(()), vec![Incoming])
    );
    setup.server.set_offline(true);
    assert_eq!(
        checked(&setup, &new, "secret").await,
        (Err((Incoming, false)), vec![Incoming])
    );
    // Nothing was added or sent.
    assert_eq!(setup.saved().accounts, [account("imap.example.org")]);
    assert_eq!(setup.server.sent_mail().len(), 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn the_login_of_a_new_pop3_account_is_checked() {
    let setup = Setup::new().await;
    let mut new = account("pop.example.org");
    new.id = AccountId::new("new").expect("test setup");
    new.smtp = None;
    new.incoming = Incoming::Pop3(PopServer {
        host: "pop.example.org".to_owned(),
        port: 995,
        security: ConnectionSecurity::Tls,
        username: "me@example.org".to_owned(),
        leave_on_server: true,
        delete_after_days: None,
        delete_when_deleted_locally: false,
    });
    let pop = setup.server.pop();
    pop.require_password("secret", std::sync::Arc::new(NoPasswords));
    let failed = |refused| Err((LoginServer::Incoming, refused));

    assert_eq!(checked(&setup, &new, "secret").await.0, Ok(()));
    assert_eq!(checked(&setup, &new, "typo").await.0, failed(true));
    pop.set_in_use(true);
    assert_eq!(checked(&setup, &new, "secret").await.0, failed(false));
    pop.set_offline(true);
    assert_eq!(checked(&setup, &new, "secret").await.0, failed(false));
    setup.engine.shutdown().await;
}

/// A password source that a login check must leave alone.
struct NoPasswords;

impl PasswordSource for NoPasswords {
    fn password(&self, account: &AccountId) -> Result<String, Error> {
        panic!("the check asked for the password of {account}");
    }

    fn rejected(&self, account: &AccountId, _password: &str) {
        panic!("the check reported the password of {account}");
    }
}
