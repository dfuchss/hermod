//! All unread and the view of the next start against the fake server: which folders and
//! accounts take part, the settings in the accounts file, and a saved view whose message is
//! gone or listed anew.

use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer};
use hermod_engine::{
    AccountConfig, AccountId, Config, ConnectionSecurity, Engine, EngineSettings, ImapServer,
    Incoming, MessageId,
};
use hermod_imap::SpecialUse;
use hermod_protocol::{
    BodyDownload, DownloadOptions, DownloadPolicy, FolderDownload, LastFolder, LastScreen,
    LastView, MessageFilter, MessageSort, SmartFolders, SmartInbox,
};
use std::path::PathBuf;
use tempfile::TempDir;

fn id(account: &str) -> AccountId {
    AccountId::new(account).expect("valid account id")
}

fn account(name: &str) -> AccountConfig {
    AccountConfig {
        id: id(name),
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
    format!("From: Ann <ann@example.org>\r\nSubject: {subject}\r\n\r\nText\r\n").into_bytes()
}

/// Two accounts, `work` and `club`, of the same server: each has the unread `inbox`, `atlas`,
/// `junk` and `old` (in a folder inside Junk).
struct Setup {
    directory: TempDir,
    server: FakeServer,
    engine: Engine<FakeConnector>,
}

impl Setup {
    async fn new() -> Self {
        let directory = TempDir::new().expect("temp dir");
        let server = FakeServer::new(CONDSTORE_MOVE_UIDPLUS);
        server.add_mailbox("Projects/Atlas");
        server.add_special_mailbox("Spam", SpecialUse::Junk);
        server.add_mailbox("Spam/Old");
        server.add_special_mailbox("Archive", SpecialUse::Archive);
        for (mailbox, subject) in [
            ("INBOX", "inbox"),
            ("Projects/Atlas", "atlas"),
            ("Spam", "junk"),
            ("Spam/Old", "old"),
        ] {
            server.deliver(mailbox, &mail(subject));
        }
        let config = Config {
            accounts: vec![account("work"), account("club")],
            ..Config::default()
        };
        config
            .save(&directory.path().join("accounts.toml"))
            .expect("save the accounts file");
        let engine = open(&directory, &server);
        for account in ["work", "club"] {
            engine.sync(&id(account)).await.expect("first sync");
        }
        Self {
            directory,
            server,
            engine,
        }
    }

    fn file(&self) -> PathBuf {
        self.directory.path().join("accounts.toml")
    }

    async fn choose(&self, settings: SmartInbox) {
        self.engine
            .set_smart_inbox(settings)
            .await
            .expect("save the settings");
    }

    async fn unread(&self, keep: &[i64]) -> Vec<i64> {
        self.engine
            .all_unread_ids(
                MessageSort::default(),
                MessageFilter::default(),
                keep.iter().copied().map(MessageId).collect(),
                Vec::new(),
            )
            .await
            .expect("list the unread")
            .iter()
            .map(|id| id.0)
            .collect()
    }

    /// The listed messages as `account/folder`, sorted.
    async fn places(&self) -> Vec<String> {
        let mut places = Vec::new();
        for account in ["work", "club"] {
            let account = id(account);
            for mailbox in self.engine.mailboxes(&account).await.expect("mailboxes") {
                if mailbox.in_all_unread && mailbox.unread_count > 0 {
                    places.push(format!("{account}/{}", mailbox.name));
                }
            }
        }
        places.sort();
        places
    }
}

fn open(directory: &TempDir, server: &FakeServer) -> Engine<FakeConnector> {
    Engine::from_config_file(
        &directory.path().join("data"),
        &directory.path().join("accounts.toml"),
        FakeConnector(server.clone()),
        EngineSettings {
            undo_window: std::time::Duration::from_mins(1),
            ..EngineSettings::default()
        },
    )
    .expect("open engine")
}

fn switched_on() -> SmartInbox {
    SmartInbox {
        all_unread: true,
        ..SmartInbox::default()
    }
}

#[tokio::test]
async fn all_unread_lists_the_chosen_folders_of_the_chosen_accounts() {
    let setup = Setup::new().await;
    assert_eq!(setup.unread(&[]).await, Vec::<i64>::new(), "off at first");
    assert_eq!(setup.places().await, Vec::<String>::new());

    setup.choose(switched_on()).await;
    assert_eq!(setup.unread(&[]).await.len(), 4);
    assert_eq!(
        setup.places().await,
        [
            "club/INBOX",
            "club/Projects/Atlas",
            "work/INBOX",
            "work/Projects/Atlas"
        ]
    );

    setup
        .choose(SmartInbox {
            folders: SmartFolders::Inboxes,
            leave_out: vec!["club".to_owned(), "nobody".to_owned(), "club".to_owned()],
            ..switched_on()
        })
        .await;
    assert_eq!(setup.places().await, ["work/INBOX"]);
    assert_eq!(setup.unread(&[]).await.len(), 1);
    assert_eq!(setup.engine.smart_inbox().leave_out, ["club"]);
}

/// Read, it stays while it is kept; moved to a folder that takes no part, it goes.
#[tokio::test]
async fn a_read_message_stays_while_it_is_kept() {
    let setup = Setup::new().await;
    setup.choose(switched_on()).await;
    let listed = setup.unread(&[]).await;
    let read = MessageId(listed[1]);
    setup
        .engine
        .set_flags(&[read], "\\Seen", true)
        .await
        .expect("mark read");
    assert_eq!(setup.unread(&listed).await, listed);
    let left: Vec<i64> = listed.iter().copied().filter(|id| *id != read.0).collect();
    assert_eq!(setup.unread(&[]).await, left);
}

/// Read, archived and taken back, it is listed again: the same message, at its old place. The
/// same mail in the other account is a message of its own and stays all the while.
#[tokio::test]
async fn an_archived_message_comes_back_with_undo() {
    let setup = Setup::new().await;
    setup.choose(switched_on()).await;
    let listed = setup.unread(&[]).await;
    let message = [MessageId(listed[1])];
    let left: Vec<i64> = listed
        .iter()
        .copied()
        .filter(|id| *id != message[0].0)
        .collect();
    setup
        .engine
        .set_flags(&message, "\\Seen", true)
        .await
        .expect("mark read");
    let action = setup
        .engine
        .archive_messages(&message)
        .await
        .expect("archive");
    assert_eq!(setup.unread(&listed).await, left);
    setup.engine.undo(action).await.expect("undo");
    assert_eq!(setup.unread(&listed).await, listed);
}

/// A folder that is not synced takes no part: what is read elsewhere would stay unread here.
#[tokio::test]
async fn a_folder_that_is_not_synced_takes_no_part() {
    let setup = Setup::new().await;
    setup.choose(switched_on()).await;
    setup
        .engine
        .set_download_options(DownloadOptions {
            account: "work".to_owned(),
            policy: DownloadPolicy {
                bodies: BodyDownload::Full,
                max_age_days: None,
                max_size_kb: None,
            },
            folders: vec![FolderDownload {
                name: "Projects/Atlas".to_owned(),
                sync: false,
                policy: None,
            }],
        })
        .await
        .expect("save the options");
    assert_eq!(
        setup.places().await,
        ["club/INBOX", "club/Projects/Atlas", "work/INBOX"]
    );
}

/// The settings are in the accounts file and there again at the next start; a removed account
/// takes its choice along, and the rest stays.
#[tokio::test]
async fn the_settings_are_kept_and_forget_a_removed_account() {
    keyring_core::set_default_store(keyring_core::mock::Store::new().expect("mock keyring"));
    let setup = Setup::new().await;
    let chosen = SmartInbox {
        leave_out: vec!["club".to_owned()],
        ..switched_on()
    };
    setup.choose(chosen.clone()).await;
    let saved = Config::load(&setup.file()).expect("load");
    assert_eq!(saved.smart_inbox, chosen);

    setup
        .engine
        .remove_account(&id("club"))
        .await
        .expect("remove the account");
    assert_eq!(setup.engine.smart_inbox(), switched_on());
    let saved = Config::load(&setup.file()).expect("load");
    assert_eq!(saved.smart_inbox, switched_on());

    let Setup {
        directory,
        server,
        engine,
    } = setup;
    engine.shutdown().await;
    drop(engine);
    assert_eq!(open(&directory, &server).smart_inbox(), switched_on());
}

fn view(message: Option<i64>) -> LastView {
    LastView {
        screen: LastScreen::Calendar,
        folder: LastFolder::Mailbox {
            account: "work".to_owned(),
            name: "INBOX".to_owned(),
        },
        message,
    }
}

#[tokio::test]
async fn the_last_view_is_there_at_the_next_start() {
    let setup = Setup::new().await;
    assert_eq!(setup.engine.last_view().await, None);
    let inbox = setup
        .engine
        .messages_named(&id("work"), "INBOX", 0, 1)
        .await
        .expect("messages")[0]
        .id;
    let saved = view(Some(inbox));
    setup.engine.save_last_view(saved.clone()).await.unwrap();
    let Setup {
        directory,
        server,
        engine,
    } = setup;
    engine.shutdown().await;
    drop(engine);
    let engine = open(&directory, &server);
    assert_eq!(engine.last_view().await, Some(saved));

    // Nothing of the mail itself is in the file.
    let file = directory.path().join("data").join("last-view.json");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains("ann@example.org"), "{text}");

    // Another message under its id (a store made anew) has another date.
    std::fs::write(
        &file,
        text.replace("\"message_date\":", "\"message_date\":1"),
    )
    .unwrap();
    assert_eq!(engine.last_view().await, Some(view(None)));
    // Cut off, or of a Hermod that wrote it differently: as without a file.
    for broken in [
        "",
        "{\"view\":{\"scre",
        "[]",
        "{\"view\":{\"folder\":\"all\"}}",
    ] {
        std::fs::write(&file, broken).unwrap();
        assert_eq!(engine.last_view().await, None, "{broken:?}");
    }
}

/// Changed right before Hermod is closed, the view is saved all the same, the newest one.
#[tokio::test]
async fn the_last_view_is_saved_by_closing() {
    let setup = Setup::new().await;
    let inbox = view(None);
    let calendar = LastView {
        screen: LastScreen::Calendar,
        ..view(None)
    };
    let close = async {
        tokio::task::yield_now().await;
        setup.engine.shutdown().await;
        let file = setup.directory.path().join("data").join("last-view.json");
        std::fs::read_to_string(file).expect("written before the pause is over")
    };
    let (first, second, written) = tokio::join!(
        setup.engine.save_last_view(inbox),
        setup.engine.save_last_view(calendar.clone()),
        close
    );
    first.expect("save");
    second.expect("save");
    assert!(written.contains("calendar"), "{written}");
    assert_eq!(setup.engine.last_view().await, Some(calendar));
}

/// A view that could not be written waits for the next chance.
#[tokio::test]
async fn a_view_that_was_not_saved_is_saved_later() {
    let setup = Setup::new().await;
    let file = setup.directory.path().join("data").join("last-view.json");
    std::fs::create_dir(&file).expect("something in the way");
    let saved = setup.engine.save_last_view(view(None)).await;
    assert!(saved.is_err(), "{saved:?}");
    std::fs::remove_dir(&file).expect("out of the way");
    setup.engine.shutdown().await;
    assert!(file.is_file());
    assert_eq!(setup.engine.last_view().await, Some(view(None)));
}

/// Deleted on the server, or its mailbox numbered anew (UIDVALIDITY): the view without it,
/// never another message.
#[tokio::test]
async fn the_last_view_leaves_out_a_message_that_is_gone() {
    let setup = Setup::new().await;
    let account = id("work");
    let first = async || {
        setup
            .engine
            .messages_named(&account, "INBOX", 0, 1)
            .await
            .expect("messages")[0]
            .id
    };
    let before = first().await;
    setup
        .engine
        .save_last_view(view(Some(before)))
        .await
        .unwrap();
    setup.server.renumber("INBOX", 77);
    setup.engine.sync(&account).await.expect("sync");
    let after = first().await;
    assert_ne!(after, before, "an id is never given twice");
    assert_eq!(setup.engine.last_view().await, Some(view(None)));

    setup
        .engine
        .save_last_view(view(Some(after)))
        .await
        .unwrap();
    for uid in setup.server.uids("INBOX") {
        setup.server.expunge("INBOX", uid);
    }
    setup.engine.sync(&account).await.expect("sync");
    assert_eq!(setup.engine.last_view().await, Some(view(None)));
    // Saved after it went, it is not named at all.
    setup
        .engine
        .save_last_view(view(Some(after)))
        .await
        .unwrap();
    assert_eq!(setup.engine.last_view().await, Some(view(None)));
}
