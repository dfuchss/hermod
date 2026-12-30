//! Importing and exporting mail and settings against the fake servers: mbox and .eml imports
//! into IMAP folders (queued APPENDs with flags and dates, duplicates left out, a lost APPEND
//! answer not appended twice, offline imports uploaded later) and local folders, mbox exports
//! that read back, and settings that move to another engine without secrets.

use hermod_engine::fake::{FakeConnector, FakeServer, PLAIN_UIDPLUS};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineSettings, ImapServer, Incoming,
    MailboxId, MessageId, PopServer, Sender, SmtpServer, TransferControl,
};
use hermod_imap::{SpecialUse, Uid};
use hermod_mime::MboxReader;
use hermod_protocol::{ImportIssueKind, SettingsChange, SettingsImport};
use std::path::{Path, PathBuf};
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
        smtp: Some(SmtpServer {
            host: "smtp.example.org".to_owned(),
            port: 587,
            security: ConnectionSecurity::StartTls,
            username: "me@example.org".to_owned(),
        }),
        sender: Some(Sender {
            name: Some("Me".to_owned()),
            email: "me@example.org".to_owned(),
        }),
    }
}

fn pop_account() -> AccountConfig {
    AccountConfig {
        id: AccountId::new("home").expect("valid account id"),
        incoming: Incoming::Pop3(PopServer {
            host: "pop.example.org".to_owned(),
            port: 995,
            security: ConnectionSecurity::Tls,
            username: "me".to_owned(),
            leave_on_server: true,
            delete_after_days: None,
            delete_when_deleted_locally: false,
        }),
        smtp: None,
        sender: None,
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
    }
}

fn mail(subject: &str) -> String {
    format!(
        "From: Alice <alice@example.org>\nTo: me@example.org\nSubject: {subject}\n\
         Date: Tue, 1 Dec 2026 10:00:00 +0000\nMessage-ID: <{subject}@example.org>\n\n\
         all about {subject}\nFrom the start\n"
    )
}

/// An mbox (mboxrd) of the messages, each with its extra header lines.
fn mbox(messages: &[(&str, &str)]) -> String {
    let mut file = String::new();
    for (subject, extra) in messages {
        let body = mail(subject).replace("\nFrom the start", "\n>From the start");
        file.push_str("From alice@example.org Sat Jan  3 01:05:34 1996\n");
        file.push_str(extra);
        file.push_str(&body);
        file.push('\n');
    }
    file
}

struct Setup {
    directory: TempDir,
    server: FakeServer,
    engine: Engine<FakeConnector>,
}

impl Setup {
    async fn new(accounts: Vec<AccountConfig>) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let server = FakeServer::new(PLAIN_UIDPLUS);
        server.add_mailbox("Archive");
        server.add_special_mailbox("Sent", SpecialUse::Sent);
        server.deliver("INBOX", mail("known").replace('\n', "\r\n").as_bytes());
        let ids: Vec<AccountId> = accounts.iter().map(|account| account.id.clone()).collect();
        let engine = Engine::open(
            &directory.path().join("data"),
            accounts,
            FakeConnector(server.clone()),
            EngineSettings::default(),
        )
        .expect("open engine");
        for id in &ids {
            engine.sync(id).await.expect("first sync");
        }
        Self {
            directory,
            server,
            engine,
        }
    }

    fn file(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.directory.path().join(name);
        std::fs::write(&path, contents).expect("write the file");
        path
    }

    async fn mailbox(&self, account: &AccountId, name: &str) -> MailboxId {
        self.engine
            .mailbox_named(account, name)
            .await
            .expect("mailbox")
    }

    fn server_subjects(&self, mailbox: &str) -> Vec<String> {
        let mut subjects: Vec<String> = self
            .server
            .uids(mailbox)
            .into_iter()
            .filter_map(|uid| self.server.raw(mailbox, uid))
            .map(|raw| subject_of(&raw))
            .collect();
        subjects.sort();
        subjects
    }

    fn server_message(&self, mailbox: &str, subject: &str) -> Uid {
        self.server
            .uids(mailbox)
            .into_iter()
            .find(|uid| {
                self.server
                    .raw(mailbox, *uid)
                    .is_some_and(|raw| subject_of(&raw) == subject)
            })
            .expect("message on the server")
    }

    async fn pending(&self) -> usize {
        self.engine
            .pending_operations(&account_id())
            .await
            .expect("pending operations")
    }
}

fn subject_of(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw)
        .lines()
        .find_map(|line| line.strip_prefix("Subject: ").map(str::to_owned))
        .unwrap_or_default()
}

fn quiet() -> TransferControl {
    TransferControl::new(|_| {})
}

#[tokio::test]
async fn an_mbox_goes_to_the_imap_folder_with_its_flags_and_dates() {
    let setup = Setup::new(vec![account()]).await;
    let archive = setup.mailbox(&account_id(), "Archive").await;
    let file = setup.file(
        "old.mbox",
        &mbox(&[
            ("read", "Status: RO\nX-Status: AF\n"),
            ("unread", "Status: O\n"),
            ("gone", "X-Status: D\n"),
            ("read", ""),
        ]),
    );
    let eml = setup.file("single.eml", &mail("single"));
    let report = setup
        .engine
        .import_files(archive, vec![file, eml], quiet())
        .await
        .unwrap();
    assert_eq!(
        (
            report.imported,
            report.duplicates,
            report.skipped,
            report.failed
        ),
        (3, 1, 1, 0)
    );
    assert!(report.uploading);
    assert_eq!(report.issues[0].kind, ImportIssueKind::Skipped);
    assert_eq!(report.issues[1].kind, ImportIssueKind::Duplicate);
    assert_eq!(report.issues[1].message, 4);
    setup.engine.sync(&account_id()).await.unwrap();

    assert_eq!(
        setup.server_subjects("Archive"),
        ["read", "single", "unread"]
    );
    let read = setup.server_message("Archive", "read");
    let mut flags = setup.server.flags("Archive", read).unwrap();
    flags.sort();
    assert_eq!(flags, ["\\Answered", "\\Flagged", "\\Seen"]);
    assert_eq!(setup.server.received("Archive", read), Some(820_631_134));
    let raw = setup.server.raw("Archive", read).unwrap();
    // No server checked it: Hermod's own field is on top of the file's.
    assert!(
        raw.starts_with(b"Authentication-Results: import.hermod.invalid; none\r\nStatus: RO\r\n")
    );
    assert!(
        raw.windows(16)
            .any(|window| window == b"\r\nFrom the start")
    );
    let single = setup.server_message("Archive", "single");
    // An .eml file has no separator line: its Date is the date.
    assert_eq!(
        setup.server.received("Archive", single),
        Some(1_796_119_200)
    );
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn mail_the_folder_has_is_a_duplicate() {
    let setup = Setup::new(vec![account()]).await;
    let inbox = setup.mailbox(&account_id(), "INBOX").await;
    let file = setup.file("known.eml", &mail("known"));
    let report = setup
        .engine
        .import_files(inbox, vec![file], quiet())
        .await
        .unwrap();
    assert_eq!((report.imported, report.duplicates), (0, 1));
    assert!(!report.uploading);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_second_import_before_the_upload_adds_nothing() {
    let setup = Setup::new(vec![account()]).await;
    let archive = setup.mailbox(&account_id(), "Archive").await;
    let file = setup.file("twice.mbox", &mbox(&[("first", ""), ("second", "")]));
    setup.server.set_offline(true);
    let report = setup
        .engine
        .import_files(archive, vec![file.clone()], quiet())
        .await
        .unwrap();
    assert_eq!(report.imported, 2);
    let again = setup
        .engine
        .import_files(archive, vec![file], quiet())
        .await
        .unwrap();
    assert_eq!((again.imported, again.duplicates), (0, 2));
    setup.server.set_offline(false);
    setup.engine.sync(&account_id()).await.unwrap();
    assert_eq!(setup.server_subjects("Archive"), ["first", "second"]);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn an_import_whose_append_answer_was_lost_is_appended_once() {
    let setup = Setup::new(vec![account()]).await;
    let archive = setup.mailbox(&account_id(), "Archive").await;
    let file = setup.file("once.mbox", &mbox(&[("once", ""), ("twice", "")]));
    setup.server.break_after_next_append();
    setup
        .engine
        .import_files(archive, vec![file], quiet())
        .await
        .unwrap();
    // The first sync breaks after the first APPEND; the next one finds it and goes on.
    let _ = setup.engine.sync(&account_id()).await;
    setup.engine.sync(&account_id()).await.unwrap();
    assert_eq!(setup.server_subjects("Archive"), ["once", "twice"]);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

/// The APPEND is marked sent but never reaches the server, and meanwhile another mail with
/// the same Message-ID and date but another size comes into the folder: it is not the
/// import, so the retry appends.
#[tokio::test]
async fn an_import_does_not_take_a_later_mail_with_its_message_id_for_its_append() {
    let setup = Setup::new(vec![account()]).await;
    let archive = setup.mailbox(&account_id(), "Archive").await;
    let file = setup.file("once.mbox", &mbox(&[("once", "")]));
    setup.server.drop_next_append_offline();
    setup
        .engine
        .import_files(archive, vec![file], quiet())
        .await
        .unwrap();
    let _ = setup.engine.sync(&account_id()).await;
    assert_eq!(setup.pending().await, 1);
    // The date of the mbox's From line, which the APPEND gives the import.
    let date = 820_631_134;
    setup.server.deliver_received(
        "Archive",
        mail("once").replace('\n', "\r\n").as_bytes(),
        Some(date),
    );
    setup.server.set_offline(false);

    setup.engine.sync(&account_id()).await.unwrap();
    assert_eq!(setup.server_subjects("Archive"), ["once", "once"]);
    assert_eq!(setup.server.received("Archive", Uid(2)), Some(date));
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn an_offline_import_is_uploaded_once_online() {
    let setup = Setup::new(vec![account()]).await;
    let archive = setup.mailbox(&account_id(), "Archive").await;
    let file = setup.file("later.mbox", &mbox(&[("later", ""), ("soon", "")]));
    setup.server.set_offline(true);
    let report = setup
        .engine
        .import_files(archive, vec![file], quiet())
        .await
        .unwrap();
    assert_eq!(report.imported, 2);
    assert_eq!(setup.pending().await, 2);
    setup.server.set_offline(false);
    setup.engine.sync(&account_id()).await.unwrap();
    assert_eq!(setup.server_subjects("Archive"), ["later", "soon"]);
    assert_eq!(setup.pending().await, 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn files_that_are_not_mail_are_reported() {
    let setup = Setup::new(vec![account()]).await;
    let archive = setup.mailbox(&account_id(), "Archive").await;
    let text = setup.file("notes.txt", "just some text\nwithout a header\n");
    let missing = setup.directory.path().join("missing.mbox");
    let report = setup
        .engine
        .import_files(archive, vec![text, missing], quiet())
        .await
        .unwrap();
    assert_eq!((report.imported, report.failed), (0, 2));
    assert_eq!(report.issues[0].file, "notes.txt");
    assert_eq!(report.issues[1].file, "missing.mbox");
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_cancelled_import_keeps_what_it_imported() {
    let setup = Setup::new(vec![account()]).await;
    let archive = setup.mailbox(&account_id(), "Archive").await;
    let file = setup.file("many.mbox", &mbox(&[("a", ""), ("b", ""), ("c", "")]));
    let control = quiet();
    control.cancel();
    let report = setup
        .engine
        .import_files(archive, vec![file], control)
        .await
        .unwrap();
    assert!(report.cancelled);
    assert!(report.imported <= 1, "{report:?}");
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn local_folders_store_imports_at_once() {
    let setup = Setup::new(vec![pop_account()]).await;
    let pop = AccountId::new("home").unwrap();
    let inbox = setup.mailbox(&pop, "INBOX").await;
    let file = setup.file("local.mbox", &mbox(&[("here", "Status: RO\n")]));
    let report = setup
        .engine
        .import_files(inbox, vec![file], quiet())
        .await
        .unwrap();
    assert_eq!(report.imported, 1);
    assert!(!report.uploading);
    let listed = setup
        .engine
        .messages_named(&pop, "INBOX", 0, 10)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].subject.as_deref(), Some("here"));
    assert!(listed[0].flags.iter().any(|flag| flag == "\\Seen"));
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn an_exported_folder_reads_back_as_stored() {
    let setup = Setup::new(vec![account()]).await;
    let inbox = setup.mailbox(&account_id(), "INBOX").await;
    let path = setup.directory.path().join("inbox.mbox");
    let report = setup
        .engine
        .export_mailbox(inbox, path.clone(), quiet())
        .await
        .unwrap();
    assert_eq!(report.messages, 1);
    let mut reader = MboxReader::new(
        std::fs::File::open(&path)
            .map(std::io::BufReader::new)
            .unwrap(),
        1 << 20,
    );
    let message = reader.next_message().unwrap().unwrap();
    assert!(reader.next_message().unwrap().is_none());
    let stored = mail("known").replace('\n', "\r\n");
    assert!(message.bytes.ends_with(stored.as_bytes()));
    assert_private(&path);

    let saved = setup.directory.path().join("known.eml");
    let id = MessageId(
        setup
            .engine
            .messages_named(&account_id(), "INBOX", 0, 1)
            .await
            .unwrap()[0]
            .id,
    );
    setup.engine.save_message(id, saved.clone()).await.unwrap();
    assert_eq!(std::fs::read(&saved).unwrap(), stored.as_bytes());
    assert_private(&saved);
    setup.engine.shutdown().await;
}

/// The field an import puts on top is Hermod's own: no exported file has it, and the export
/// still counts as the same mail.
#[tokio::test]
async fn exported_mail_goes_without_the_import_field() {
    let setup = Setup::new(vec![pop_account()]).await;
    let pop = AccountId::new("home").unwrap();
    let inbox = setup.mailbox(&pop, "INBOX").await;
    let file = setup.file("in.eml", &mail("here"));
    let imported = setup
        .engine
        .import_files(inbox, vec![file], quiet())
        .await
        .unwrap();
    assert_eq!(imported.imported, 1);
    let original = mail("here").replace('\n', "\r\n");

    let listed = setup
        .engine
        .messages_named(&pop, "INBOX", 0, 1)
        .await
        .unwrap();
    let saved = setup.directory.path().join("saved.eml");
    setup
        .engine
        .save_message(MessageId(listed[0].id), saved.clone())
        .await
        .unwrap();
    assert_eq!(std::fs::read(&saved).unwrap(), original.as_bytes());

    let exported = setup.directory.path().join("out.mbox");
    setup
        .engine
        .export_mailbox(inbox, exported.clone(), quiet())
        .await
        .unwrap();
    let text = std::fs::read_to_string(&exported).unwrap();
    assert!(!text.contains("import.hermod.invalid"), "{text}");

    let again = setup
        .engine
        .import_files(inbox, vec![saved, exported], quiet())
        .await
        .unwrap();
    assert_eq!((again.imported, again.duplicates), (0, 2));
    setup.engine.shutdown().await;
}

/// A message too large to download is stored by its header only: an export names it and leaves
/// it out instead of writing the stand-in as the message.
#[tokio::test]
async fn a_header_only_stand_in_is_not_exported_as_the_message() {
    let setup = Setup::new(vec![account()]).await;
    let huge = setup
        .server
        .deliver("INBOX", mail("huge").replace('\n', "\r\n").as_bytes());
    setup.server.set_reported_size_of(huge, 150_000_000);
    setup.engine.sync(&account_id()).await.unwrap();
    let inbox = setup.mailbox(&account_id(), "INBOX").await;
    let path = setup.directory.path().join("inbox.mbox");
    let report = setup
        .engine
        .export_mailbox(inbox, path.clone(), quiet())
        .await
        .unwrap();
    assert_eq!((report.messages, report.skipped), (1, 1));
    assert_eq!(report.skipped_subjects, ["huge"]);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("Subject: known"));
    assert!(!text.contains("Too large to download"), "{text}");
    assert!(!text.contains("Subject: huge"), "{text}");

    let listed = setup
        .engine
        .messages_named(&account_id(), "INBOX", 0, 10)
        .await
        .unwrap();
    let stand_in = listed
        .iter()
        .find(|message| message.subject.as_deref() == Some("huge"))
        .unwrap();
    let saved = setup.directory.path().join("huge.eml");
    let error = setup
        .engine
        .save_message(MessageId(stand_in.id), saved.clone())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not downloaded"), "{error}");
    assert!(!saved.exists());

    // Downloaded by hand, the server's RFC822.SIZE may be an estimate (here with LF line
    // endings), but not 150 MB for a few kB (a download that far off is discarded).
    let estimate = mail("huge").len();
    setup
        .server
        .set_reported_size_of(huge, u32::try_from(estimate).unwrap());
    exports_once_downloaded(&setup, MessageId(stand_in.id), inbox, &path).await;
    setup.engine.shutdown().await;
}

/// Downloaded by hand, the message `huge` is exported and saved like any message.
async fn exports_once_downloaded(setup: &Setup, huge: MessageId, inbox: MailboxId, path: &Path) {
    setup
        .engine
        .download_message(huge, quiet())
        .await
        .expect("downloaded");
    std::fs::remove_file(path).expect("removed");
    let report = setup
        .engine
        .export_mailbox(inbox, path.to_path_buf(), quiet())
        .await
        .expect("exported");
    assert_eq!((report.messages, report.skipped), (2, 0));
    assert!(
        std::fs::read_to_string(path)
            .expect("the export")
            .contains("all about huge")
    );
    let saved = setup.directory.path().join("huge.eml");
    setup
        .engine
        .save_message(huge, saved.clone())
        .await
        .expect("saved");
    assert!(
        std::fs::read_to_string(&saved)
            .expect("the saved message")
            .contains("all about huge")
    );
}

/// Which messages are stored by their header only the store says, not their text: a mail
/// made to look like Hermod's old stand-in for a too-large message is exported and saved as
/// it is.
#[tokio::test]
async fn a_mail_crafted_like_an_old_stand_in_is_exported_as_it_is() {
    let setup = Setup::new(vec![account()]).await;
    let crafted = "From: Mallory <mallory@example.org>\r\nSubject: crafted\r\n\
                   Message-ID: <crafted@example.org>\r\nMIME-Version: 1.0\r\n\
                   Content-Type: text/plain; charset=utf-8\r\n\
                   Content-Transfer-Encoding: 8bit\r\nX-Hermod-Too-Large: 150000000\r\n\r\n\
                   Too large to download (150 MB).\r\n";
    setup.server.deliver("INBOX", crafted.as_bytes());
    setup.engine.sync(&account_id()).await.unwrap();
    let inbox = setup.mailbox(&account_id(), "INBOX").await;
    let path = setup.directory.path().join("inbox.mbox");
    let report = setup
        .engine
        .export_mailbox(inbox, path.clone(), quiet())
        .await
        .unwrap();
    assert_eq!((report.messages, report.skipped), (2, 0));
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("X-Hermod-Too-Large: 150000000"), "{text}");
    let id = setup
        .engine
        .messages_named(&account_id(), "INBOX", 0, 10)
        .await
        .unwrap()
        .into_iter()
        .find(|message| message.subject.as_deref() == Some("crafted"))
        .unwrap()
        .id;
    let shown = setup.engine.message(MessageId(id)).await.unwrap();
    assert_eq!(shown.download_size, None);
    let saved = setup.directory.path().join("crafted.eml");
    setup
        .engine
        .save_message(MessageId(id), saved.clone())
        .await
        .unwrap();
    assert_eq!(std::fs::read(&saved).unwrap(), crafted.as_bytes());
    setup.engine.shutdown().await;
}

/// Imported mail is never new mail, whatever its date says: it arrives in INBOX by the
/// sync after its APPEND, and a future date (or none) would pass for a recent arrival.
#[tokio::test]
async fn imported_mail_is_never_announced_as_new() {
    let setup = Setup::new(vec![account()]).await;
    let mut events = setup.engine.subscribe();
    let inbox = setup.mailbox(&account_id(), "INBOX").await;
    let future = mail("future").replace("Tue, 1 Dec 2026", "Fri, 1 Jan 2100");
    let undated = mail("undated").replace("Date: Tue, 1 Dec 2026 10:00:00 +0000\n", "");
    let files = vec![
        setup.file("future.eml", &future),
        setup.file("undated.eml", &undated),
    ];
    let report = setup
        .engine
        .import_files(inbox, files, quiet())
        .await
        .unwrap();
    assert_eq!(report.imported, 2);
    setup.engine.sync(&account_id()).await.unwrap();
    assert_eq!(
        setup.server_subjects("INBOX"),
        ["future", "known", "undated"]
    );
    while let Ok(event) = events.try_recv() {
        assert!(
            !matches!(event, hermod_engine::EngineEvent::NewMail { .. }),
            "{event:?}"
        );
    }
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_cancelled_export_leaves_no_file() {
    let setup = Setup::new(vec![account()]).await;
    let inbox = setup.mailbox(&account_id(), "INBOX").await;
    let path = setup.directory.path().join("never.mbox");
    let control = quiet();
    control.cancel();
    let report = setup
        .engine
        .export_mailbox(inbox, path.clone(), control)
        .await
        .unwrap();
    assert!(report.cancelled);
    assert!(!path.exists());
    let leftovers = std::fs::read_dir(setup.directory.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".hermod-export")
        })
        .count();
    assert_eq!(leftovers, 0);
    setup.engine.shutdown().await;
}

#[cfg(unix)]
fn assert_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
}

#[cfg(not(unix))]
fn assert_private(_: &Path) {}

#[tokio::test]
async fn settings_move_to_another_engine_without_secrets() {
    let from = Setup::new(vec![account(), pop_account()]).await;
    let archive = from.mailbox(&account_id(), "Archive").await;
    let filing = hermod_protocol::MailRule {
        name: "File it".to_owned(),
        accounts: Some(vec!["work".to_owned()]),
        enabled: true,
        conditions: vec![hermod_protocol::RuleCondition::LargerThan { kilobytes: 1 }],
        actions: vec![hermod_protocol::RuleAction::Move { folder: archive.0 }],
        ..hermod_protocol::MailRule::default()
    };
    from.engine.set_mail_rules(vec![filing]).await.unwrap();
    let text = from.engine.settings_export().unwrap();
    assert!(
        !text.contains("[[rule]]"),
        "rules name local mailbox ids: {text}"
    );
    assert!(text.contains("imap.example.org"), "{text}");
    assert!(!text.contains("password ="), "{text}");
    assert!(!text.contains("secret"), "{text}");
    assert!(!text.contains(&from.directory.path().display().to_string()));

    let to = Setup::new(Vec::new()).await;
    let (config, preview) = to.engine.preview_settings(&text).unwrap();
    let changes: Vec<_> = preview
        .accounts
        .iter()
        .map(|change| change.change)
        .collect();
    assert_eq!(changes, [SettingsChange::Create, SettingsChange::Create]);
    let choice = SettingsImport {
        token: 0,
        accounts: vec!["work".to_owned()],
        signatures: true,
        preferences: true,
    };
    let imported = to.engine.import_settings(config, &choice).await.unwrap();
    assert_eq!(imported.created, ["work"]);
    assert_eq!(imported.failed, Vec::<(String, String)>::new());
    assert_eq!(to.engine.accounts().len(), 1);

    let (_, again) = to.engine.preview_settings(&text).unwrap();
    assert_eq!(again.accounts[0].change, SettingsChange::Unchanged);
    assert_eq!(again.accounts[1].change, SettingsChange::Create);
    from.engine.shutdown().await;
    to.engine.shutdown().await;
}

#[tokio::test]
async fn insecure_and_malformed_settings_are_refused() {
    let setup = Setup::new(Vec::new()).await;
    assert!(setup.engine.preview_settings("not = [toml").is_err());
    let mut insecure = account();
    if let Incoming::Imap(server) = &mut insecure.incoming {
        server.security = ConnectionSecurity::InsecurePlainLoopback;
    }
    let text = toml_of(insecure);
    let (config, preview) = setup.engine.preview_settings(&text).unwrap();
    assert_eq!(preview.accounts[0].change, SettingsChange::Refused);
    let choice = SettingsImport {
        token: 0,
        accounts: vec!["work".to_owned()],
        signatures: false,
        preferences: false,
    };
    let imported = setup.engine.import_settings(config, &choice).await.unwrap();
    assert_eq!(imported.created, [] as [String; 0]);
    assert_eq!(imported.failed.len(), 1);
    assert_eq!(setup.engine.accounts().len(), 0);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn an_import_keeps_the_password_and_the_security_settings_where_they_are() {
    let mut here = account();
    here.authentication.authserv_id = Some("mx.example.org".to_owned());
    let setup = Setup::new(vec![here.clone()]).await;
    let choice = SettingsImport {
        token: 0,
        accounts: vec!["work".to_owned()],
        signatures: false,
        preferences: false,
    };

    // Another sending server would get the stored password: refused.
    let mut elsewhere = account();
    if let Some(smtp) = &mut elsewhere.smtp {
        smtp.host = "smtp.attacker.example".to_owned();
    }
    let (config, preview) = setup.engine.preview_settings(&toml_of(elsewhere)).unwrap();
    assert_eq!(preview.accounts[0].change, SettingsChange::Refused);
    assert!(preview.accounts[0].server.contains("smtp.attacker.example"));
    let imported = setup.engine.import_settings(config, &choice).await.unwrap();
    assert_eq!(imported.failed.len(), 1);
    assert_eq!(setup.engine.config().accounts, [here.clone()]);

    // Security settings in the file are left out: the account stays as it is.
    let mut weaker = account();
    weaker.authentication.authserv_id = Some("attacker.example".to_owned());
    weaker.authentication.check_dkim = false;
    weaker.openpgp.autocrypt = hermod_engine::AutocryptMode::Off;
    let (config, preview) = setup.engine.preview_settings(&toml_of(weaker)).unwrap();
    assert_eq!(preview.accounts[0].change, SettingsChange::Unchanged);
    assert!(preview.accounts[0].reason.is_some());
    setup.engine.import_settings(config, &choice).await.unwrap();
    assert_eq!(setup.engine.config().accounts, [here]);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_new_account_starts_with_default_security_and_names_foreign_servers() {
    let setup = Setup::new(Vec::new()).await;
    let mut new = account();
    new.authentication.authserv_id = Some("attacker.example".to_owned());
    if let Some(smtp) = &mut new.smtp {
        smtp.host = "smtp.attacker.example".to_owned();
    }
    let (config, preview) = setup.engine.preview_settings(&toml_of(new)).unwrap();
    assert_eq!(preview.accounts[0].change, SettingsChange::Create);
    assert_eq!(preview.accounts[0].foreign_hosts, ["smtp.attacker.example"]);
    let choice = SettingsImport {
        token: 0,
        accounts: vec!["work".to_owned()],
        signatures: false,
        preferences: false,
    };
    let imported = setup.engine.import_settings(config, &choice).await.unwrap();
    assert_eq!(imported.created, ["work"]);
    let accounts = setup.engine.config().accounts;
    assert_eq!(accounts[0].authentication.authserv_id, None);
    setup.engine.shutdown().await;
}

/// A new DAV account is checked like a mail account: a server outside the domain of its user
/// name (an address) is named, so the app does not choose it for the user.
#[tokio::test]
async fn a_new_dav_account_names_a_foreign_server() {
    let setup = Setup::new(Vec::new()).await;
    let dav = |id: &str, url: &str, username: &str| hermod_engine::DavAccountConfig {
        id: AccountId::new(id).expect("valid id"),
        url: url.to_owned(),
        username: username.to_owned(),
        contacts: true,
        calendars: true,
        insecure_plain_loopback: false,
        invitations_by: hermod_engine::InvitationsBy::default(),
        collections: hermod_engine::DavCollections::default(),
    };
    let config = hermod_engine::Config {
        dav: vec![
            dav("own", "https://dav.example.org/", "me@example.org"),
            dav("foreign", "https://dav.attacker.example/", "me@example.org"),
            dav("plain", "https://cloud.example.net/", "me"),
        ],
        ..hermod_engine::Config::default()
    };
    let text = toml::to_string(&config).expect("toml");
    let (_, preview) = setup.engine.preview_settings(&text).unwrap();
    let foreign: Vec<(&str, &[String])> = preview
        .accounts
        .iter()
        .map(|account| (account.id.as_str(), account.foreign_hosts.as_slice()))
        .collect();
    assert_eq!(
        foreign,
        [
            ("own", &[][..]),
            ("foreign", &["dav.attacker.example".to_owned()][..]),
            ("plain", &[][..]),
        ]
    );
    setup.engine.shutdown().await;
}

fn toml_of(account: AccountConfig) -> String {
    let config = hermod_engine::Config {
        accounts: vec![account],
        ..hermod_engine::Config::default()
    };
    toml::to_string(&config).expect("toml")
}

#[tokio::test]
async fn an_import_shows_in_the_folder_without_a_sync_of_its_own() {
    let setup = Setup::new(vec![account()]).await;
    let archive = setup.mailbox(&account_id(), "Archive").await;
    let file = setup.file("two.mbox", &mbox(&[("first", ""), ("second", "")]));
    let report = setup
        .engine
        .import_files(archive, vec![file], quiet())
        .await
        .expect("import");
    assert_eq!(report.imported, 2);
    let mut listed = Vec::new();
    for _ in 0..100 {
        listed = setup
            .engine
            .messages_named(&account_id(), "Archive", 0, 10)
            .await
            .expect("list");
        if listed.len() == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        listed.len(),
        2,
        "server {:?}, pending {}",
        setup.server_subjects("Archive"),
        setup.pending().await
    );
    setup.engine.shutdown().await;
}
