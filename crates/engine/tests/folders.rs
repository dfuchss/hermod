//! Folder management against the fake server: created, renamed and deleted here at once,
//! queued while offline, replayed in order, refused for special folders.

use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineEvent, EngineSettings, Error,
    ImapServer, Incoming, MailboxId, MessageId,
};
use hermod_imap::{SpecialUse, Uid};
use tempfile::TempDir;

fn account_id() -> AccountId {
    AccountId::new("work").expect("valid account id")
}

fn account() -> AccountConfig {
    AccountConfig {
        id: account_id(),
        incoming: Incoming::Imap(ImapServer {
            host: "imap.example.org".to_owned(),
            port: 993,
            security: ConnectionSecurity::Tls,
            username: "me@example.org".to_owned(),
        }),
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
        smtp: None,
        sender: None,
    }
}

fn mail(subject: &str) -> Vec<u8> {
    format!(
        "From: Alice <alice@example.org>\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
         Message-ID: <{subject}@example.org>\r\n\r\nabout {subject}\r\n"
    )
    .into_bytes()
}

struct Setup {
    _directory: TempDir,
    server: FakeServer,
    engine: Engine<FakeConnector>,
}

impl Setup {
    /// A synced account with Trash and Sent, INBOX holding `subjects`, and `folders`.
    async fn new(subjects: &[&str], folders: &[&str]) -> Self {
        Self::with_settings(subjects, folders, EngineSettings::default()).await
    }

    async fn with_settings(subjects: &[&str], folders: &[&str], settings: EngineSettings) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let server = FakeServer::new(CONDSTORE_MOVE_UIDPLUS);
        server.add_special_mailbox("Trash", SpecialUse::Trash);
        server.add_special_mailbox("Sent", SpecialUse::Sent);
        for folder in folders {
            server.add_mailbox(folder);
        }
        for subject in subjects {
            server.deliver("INBOX", &mail(subject));
        }
        let engine = Engine::open(
            directory.path(),
            vec![account()],
            FakeConnector(server.clone()),
            settings,
        )
        .expect("open engine");
        engine.sync(&account_id()).await.expect("first sync");
        Self {
            _directory: directory,
            server,
            engine,
        }
    }

    /// The stored mailbox names the sidebar lists.
    async fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .engine
            .mailboxes(&account_id())
            .await
            .expect("mailboxes")
            .into_iter()
            .map(|mailbox| mailbox.name)
            .collect();
        names.sort();
        names
    }

    async fn mailbox(&self, name: &str) -> MailboxId {
        self.engine
            .mailbox_named(&account_id(), name)
            .await
            .expect("mailbox")
    }

    async fn message(&self, mailbox: &str, subject: &str) -> MessageId {
        self.engine
            .messages_named(&account_id(), mailbox, 0, 100)
            .await
            .expect("messages")
            .into_iter()
            .find(|message| message.subject.as_deref() == Some(subject))
            .map(|message| MessageId(message.id))
            .expect("message")
    }

    async fn sync(&self) {
        self.engine.sync(&account_id()).await.expect("sync");
    }

    async fn pending(&self) -> usize {
        self.engine
            .pending_operations(&account_id())
            .await
            .expect("pending")
    }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[tokio::test]
async fn folders_are_created_nested_renamed_and_moved_on_the_server() {
    let setup = Setup::new(&[], &[]).await;
    let projects = setup
        .engine
        .create_mailbox(&account_id(), None, "Projects")
        .await
        .unwrap();
    let q3 = setup
        .engine
        .create_mailbox(&account_id(), Some(projects), " Entwürfe Q3 ")
        .await
        .unwrap();
    setup.sync().await;
    assert!(
        setup
            .server
            .mailbox_names()
            .contains(&"Projects/Entw&APw-rfe Q3".to_owned())
    );
    let shown = setup.engine.mailboxes(&account_id()).await.unwrap();
    let nested = shown.iter().find(|mailbox| mailbox.id == q3.0).unwrap();
    assert_eq!(nested.display_name, "Projects/Entwürfe Q3");

    // Renaming the parent takes the folder inside along, and keeps both ids.
    setup
        .engine
        .rename_mailbox(projects, None, "Work")
        .await
        .unwrap();
    setup.sync().await;
    assert_eq!(
        setup.server.mailbox_names(),
        strings(&["INBOX", "Sent", "Trash", "Work", "Work/Entw&APw-rfe Q3"])
    );
    assert_eq!(setup.mailbox("Work").await, projects);
    assert_eq!(setup.mailbox("Work/Entw&APw-rfe Q3").await, q3);

    // Moving a folder into another parent, and back to the top.
    let archive = setup
        .engine
        .create_mailbox(&account_id(), None, "Old")
        .await
        .unwrap();
    setup
        .engine
        .rename_mailbox(q3, Some(archive), "Q3")
        .await
        .unwrap();
    setup.sync().await;
    assert!(setup.server.mailbox_names().contains(&"Old/Q3".to_owned()));
    setup.engine.rename_mailbox(q3, None, "Q3").await.unwrap();
    setup.sync().await;
    assert!(setup.server.mailbox_names().contains(&"Q3".to_owned()));
    assert_eq!(setup.mailbox("Q3").await, q3);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_deleted_folder_moves_its_mail_to_trash_first() {
    let setup = Setup::new(&["keep"], &["Lists"]).await;
    let message = setup.message("INBOX", "keep").await;
    let lists = setup.mailbox("Lists").await;
    setup.engine.move_message(message, lists).await.unwrap();
    setup.sync().await;
    assert_eq!(setup.server.uids("Lists").len(), 1);

    setup.engine.delete_mailbox(lists).await.unwrap();
    // Gone from the sidebar at once.
    assert!(!setup.names().await.contains(&"Lists".to_owned()));
    setup.sync().await;
    assert!(!setup.server.mailbox_names().contains(&"Lists".to_owned()));
    assert_eq!(setup.server.uids("Trash").len(), 1);
    assert_eq!(setup.message("Trash", "keep").await, message);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn folder_changes_wait_offline_and_replay_in_order() {
    let setup = Setup::new(&["one"], &["Old"]).await;
    let old = setup.mailbox("Old").await;
    setup.server.set_offline(true);

    let created = setup
        .engine
        .create_mailbox(&account_id(), None, "Fresh")
        .await
        .unwrap();
    setup
        .engine
        .rename_mailbox(created, None, "Fresher")
        .await
        .unwrap();
    setup.engine.rename_mailbox(old, None, "New").await.unwrap();
    // The sidebar shows the changes while offline.
    assert_eq!(
        setup.names().await,
        strings(&["Fresher", "INBOX", "New", "Sent", "Trash"])
    );
    assert!(setup.engine.sync(&account_id()).await.is_err());
    assert_eq!(setup.pending().await, 3);

    setup.server.set_offline(false);
    setup.sync().await;
    assert_eq!(
        setup.server.mailbox_names(),
        strings(&["Fresher", "INBOX", "New", "Sent", "Trash"])
    );
    assert_eq!(setup.mailbox("Fresher").await, created);
    assert_eq!(setup.mailbox("New").await, old);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_rename_keeps_the_changes_queued_for_the_folder() {
    let setup = Setup::new(&["one", "two"], &["Old"]).await;
    let old = setup.mailbox("Old").await;
    let one = setup.message("INBOX", "one").await;
    let two = setup.message("INBOX", "two").await;
    setup.engine.move_message(two, old).await.unwrap();
    setup.sync().await;
    setup.server.set_offline(true);

    // Queued against the folder's id before and after the rename.
    setup.engine.move_message(one, old).await.unwrap();
    setup.engine.set_flag(two, "\\Flagged", true).await.unwrap();
    setup.engine.rename_mailbox(old, None, "New").await.unwrap();
    setup.engine.set_flag(one, "\\Seen", true).await.unwrap();
    assert!(setup.engine.sync(&account_id()).await.is_err());

    setup.server.set_offline(false);
    setup.sync().await;
    assert_eq!(setup.server.uids("New"), [Uid(1), Uid(2)]);
    assert_eq!(
        setup.server.flags("New", Uid(1)),
        Some(strings(&["\\Flagged"]))
    );
    assert_eq!(
        setup.server.flags("New", Uid(2)),
        Some(strings(&["\\Seen"]))
    );
    assert_eq!(setup.mailbox("New").await, old);
    assert_eq!(setup.message("New", "one").await, one);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn special_folders_and_the_inbox_cannot_be_renamed_or_deleted() {
    let setup = Setup::new(&[], &["Parent", "Parent/Child"]).await;
    let inbox = setup.mailbox("INBOX").await;
    let trash = setup.mailbox("Trash").await;
    let parent = setup.mailbox("Parent").await;
    let child = setup.mailbox("Parent/Child").await;
    let refused = |result: Result<(), Error>| matches!(result, Err(Error::Folder(_)));
    assert!(refused(
        setup.engine.rename_mailbox(trash, None, "Bin").await
    ));
    assert!(refused(setup.engine.delete_mailbox(trash).await));
    assert!(refused(
        setup.engine.rename_mailbox(inbox, None, "In").await
    ));
    assert!(refused(setup.engine.delete_mailbox(inbox).await));
    // Not into itself, not over a taken name, not with a folder inside, not a bad name.
    assert!(refused(
        setup.engine.rename_mailbox(parent, Some(child), "P").await
    ));
    assert!(refused(
        setup.engine.rename_mailbox(child, None, "Sent").await
    ));
    assert!(refused(setup.engine.delete_mailbox(parent).await));
    for bad in ["", "a/b", "50%", "INBOX"] {
        assert!(
            setup
                .engine
                .create_mailbox(&account_id(), None, bad)
                .await
                .is_err(),
            "{bad:?}"
        );
    }
    assert_eq!(setup.pending().await, 0);
    assert_eq!(
        setup.server.mailbox_names(),
        strings(&["INBOX", "Parent", "Parent/Child", "Sent", "Trash"])
    );
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_refused_rename_is_reported_and_taken_back() {
    let setup = Setup::new(&[], &["Mine"]).await;
    let mine = setup.mailbox("Mine").await;
    let mut events = setup.engine.subscribe();
    // Another client took the name after the last sync.
    setup.server.add_mailbox("Theirs");
    setup
        .engine
        .rename_mailbox(mine, None, "Theirs")
        .await
        .unwrap();
    setup.sync().await;
    let mut reported = false;
    while let Ok(event) = events.try_recv() {
        reported |= matches!(event, EngineEvent::OperationFailed { .. });
    }
    assert!(reported);
    assert_eq!(setup.mailbox("Mine").await, mine);
    assert!(setup.server.mailbox_names().contains(&"Mine".to_owned()));
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_folder_with_new_mail_on_the_server_is_not_deleted_and_its_mail_comes_back() {
    let setup = Setup::new(&["keep"], &["Lists"]).await;
    let message = setup.message("INBOX", "keep").await;
    let lists = setup.mailbox("Lists").await;
    setup.engine.move_message(message, lists).await.unwrap();
    setup.sync().await;
    let mut events = setup.engine.subscribe();

    setup.engine.delete_mailbox(lists).await.unwrap();
    // Mail arrives in the folder before the delete reaches the server.
    setup.server.deliver("Lists", &mail("late"));
    setup.sync().await;

    let mut reported = false;
    while let Ok(event) = events.try_recv() {
        reported |= matches!(event, EngineEvent::OperationFailed { .. });
    }
    assert!(reported);
    assert!(setup.server.mailbox_names().contains(&"Lists".to_owned()));
    assert!(setup.names().await.contains(&"Lists".to_owned()));
    // The message moved to Trash for the delete is moved back.
    setup.sync().await;
    assert_eq!(setup.server.uids("Lists").len(), 2);
    assert_eq!(setup.server.uids("Trash"), []);
    assert_eq!(setup.message("Lists", "keep").await, message);
    setup.message("Lists", "late").await;
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_server_folder_named_like_a_waiting_rename_does_not_sync_into_it() {
    let settings = EngineSettings {
        undo_window: std::time::Duration::from_mins(1),
        ..EngineSettings::default()
    };
    let setup = Setup::with_settings(&["one"], &["Mine"], settings).await;
    setup.server.deliver("Mine", &mail("mine"));
    setup.sync().await;
    let mine = setup.mailbox("Mine").await;
    // A held delete heads the queue, so the rename waits behind it through the next sync.
    let one = setup.message("INBOX", "one").await;
    setup.engine.delete_message(one).await.unwrap();
    setup
        .engine
        .rename_mailbox(mine, None, "Theirs")
        .await
        .unwrap();
    // Another client created the target name meanwhile.
    setup.server.add_mailbox("Theirs");
    setup.server.deliver("Theirs", &mail("theirs"));
    setup.server.deliver("Theirs", &mail("more"));
    setup.sync().await;

    let subjects: Vec<Option<String>> = setup
        .engine
        .messages(mine, 0, 100)
        .await
        .expect("messages")
        .into_iter()
        .map(|message| message.subject)
        .collect();
    assert_eq!(subjects, [Some("mine".to_owned())]);
    assert_eq!(setup.mailbox("Theirs").await, mine);
    setup.engine.shutdown().await;
}
