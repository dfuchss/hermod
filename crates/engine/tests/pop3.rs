//! POP3 accounts against the fake maildrop: downloads into the local Inbox without duplicates,
//! deletes on the server only what the options say and only once it is stored, survives
//! crashes and broken connections without losing mail, and keeps local changes local.

use hermod_engine::fake::{FakeConnector, FakePopServer, FakeServer, PLAIN, Stall};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineSettings, Error, ImapServer,
    Incoming, MessageId, PasswordSource, PopServer, SendOptions, Sender, SmtpServer,
    TransferControl,
};
use hermod_mime::{Draft, Mailbox};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

fn account_id() -> AccountId {
    AccountId::new("home").expect("valid account id")
}

/// Leaves mail on the server and deletes nothing, unless `options` changes that.
fn account(options: impl FnOnce(&mut PopServer)) -> AccountConfig {
    let mut server = PopServer {
        host: "pop.example.org".to_owned(),
        port: 995,
        security: ConnectionSecurity::Tls,
        username: "me".to_owned(),
        leave_on_server: true,
        delete_after_days: None,
        delete_when_deleted_locally: false,
    };
    options(&mut server);
    AccountConfig {
        id: account_id(),
        incoming: Incoming::Pop3(server),
        smtp: Some(SmtpServer {
            host: "smtp.example.org".to_owned(),
            port: 587,
            security: ConnectionSecurity::StartTls,
            username: "me".to_owned(),
        }),
        sender: Some(Sender {
            name: Some("Me".to_owned()),
            email: "me@example.org".to_owned(),
        }),
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
    }
}

fn mail(subject: &str) -> Vec<u8> {
    format!(
        "From: Alice <alice@example.org>\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
         Date: Tue, 1 Dec 2026 10:00:00 +0000\r\nMessage-ID: <{subject}@example.org>\r\n\r\n\
         all about {subject}\r\n"
    )
    .into_bytes()
}

fn open(server: &FakeServer, directory: &Path, config: AccountConfig) -> Engine<FakeConnector> {
    Engine::open(
        directory,
        vec![config],
        FakeConnector(server.clone()),
        EngineSettings::default(),
    )
    .expect("open engine")
}

async fn subjects(engine: &Engine<FakeConnector>, mailbox: &str) -> Vec<String> {
    let mut subjects: Vec<String> = engine
        .messages_named(&account_id(), mailbox, 0, 100)
        .await
        .expect("list messages")
        .into_iter()
        .filter_map(|message| message.subject)
        .collect();
    subjects.sort();
    subjects
}

async fn message(engine: &Engine<FakeConnector>, mailbox: &str, subject: &str) -> MessageId {
    let found = engine
        .messages_named(&account_id(), mailbox, 0, 100)
        .await
        .expect("list messages")
        .into_iter()
        .find(|message| message.subject.as_deref() == Some(subject))
        .unwrap_or_else(|| panic!("{subject} in {mailbox}"));
    MessageId(found.id)
}

/// Delivers a message per subject; returns their unique ids.
fn deliver(pop: &FakePopServer, subjects: &[&str]) -> Vec<String> {
    subjects
        .iter()
        .map(|subject| pop.deliver(&mail(subject)))
        .collect()
}

/// A POP3 account with its engine on the fake server.
struct Setup {
    directory: TempDir,
    server: FakeServer,
    pop: FakePopServer,
    engine: Engine<FakeConnector>,
}

impl Setup {
    fn new(options: impl FnOnce(&mut PopServer)) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let server = FakeServer::new(PLAIN);
        let pop = server.pop();
        let engine = open(&server, directory.path(), account(options));
        Self {
            directory,
            server,
            pop,
            engine,
        }
    }

    async fn sync(&self) {
        self.engine.sync(&account_id()).await.expect("sync");
    }

    async fn inbox(&self) -> Vec<String> {
        subjects(&self.engine, "INBOX").await
    }
}

#[tokio::test]
async fn local_mailboxes_exist_before_the_first_poll() {
    let setup = Setup::new(|_| {});
    let mut names: Vec<(String, Option<String>)> = setup
        .engine
        .mailboxes(&account_id())
        .await
        .unwrap()
        .into_iter()
        .map(|mailbox| (mailbox.name, mailbox.special_use))
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            ("Archive".to_owned(), Some("\\Archive".to_owned())),
            ("Drafts".to_owned(), Some("\\Drafts".to_owned())),
            ("INBOX".to_owned(), None),
            ("Junk".to_owned(), Some("\\Junk".to_owned())),
            ("Sent".to_owned(), Some("\\Sent".to_owned())),
            ("Trash".to_owned(), Some("\\Trash".to_owned())),
        ]
    );
}

#[tokio::test]
async fn repeated_polls_download_each_message_once_and_leave_it_on_the_server() {
    let setup = Setup::new(|_| {});
    let uidls = deliver(&setup.pop, &["one", "two"]);
    setup.sync().await;
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["one", "two"]);
    assert_eq!(setup.pop.retrieved(), 2);

    deliver(&setup.pop, &["three"]);
    setup.sync().await;
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["one", "three", "two"]);
    assert_eq!(setup.pop.retrieved(), 3);
    assert_eq!(setup.pop.uidls().len(), 3, "left on the server");
    assert!(setup.pop.uidls().starts_with(&uidls));

    // Indexed and readable like IMAP mail.
    let found = setup.engine.search("three", 10).await.unwrap();
    assert_eq!(found.len(), 1);
    let shown = setup.engine.message(MessageId(found[0].id)).await.unwrap();
    assert_eq!(shown.body_text.trim(), "all about three");
    assert_eq!(shown.mailbox, "INBOX");
}

#[tokio::test]
async fn restart_downloads_nothing_again() {
    let directory = TempDir::new().unwrap();
    let server = FakeServer::new(PLAIN);
    deliver(&server.pop(), &["one", "two"]);
    let engine = open(&server, directory.path(), account(|_| {}));
    engine.sync(&account_id()).await.unwrap();
    engine.shutdown().await;
    drop(engine);

    let engine = open(&server, directory.path(), account(|_| {}));
    engine.sync(&account_id()).await.unwrap();
    assert_eq!(subjects(&engine, "INBOX").await, ["one", "two"]);
    assert_eq!(server.pop().retrieved(), 2);
}

#[tokio::test]
async fn without_leave_on_server_stored_mail_is_deleted_there() {
    let setup = Setup::new(|server| server.leave_on_server = false);
    deliver(&setup.pop, &["one", "two"]);
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["one", "two"]);
    assert_eq!(setup.pop.uidls(), Vec::<String>::new());

    deliver(&setup.pop, &["three"]);
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["one", "three", "two"]);
    assert_eq!(setup.pop.uidls(), Vec::<String>::new());
}

#[tokio::test]
async fn mail_is_deleted_on_the_server_only_after_the_set_days() {
    let setup = Setup::new(|server| server.delete_after_days = Some(7));
    let uidls = deliver(&setup.pop, &["old", "new"]);
    setup.sync().await;
    assert_eq!(setup.pop.uidls(), uidls, "too young to go");

    // "old" was downloaded eight days ago.
    let index = rusqlite::Connection::open(setup.directory.path().join("index.sqlite")).unwrap();
    index
        .execute(
            "UPDATE pop_messages SET downloaded_at = downloaded_at - 8 * 86400 WHERE uidl = ?1",
            [&uidls[0]],
        )
        .unwrap();
    // Not yet downloaded mail is never deleted, however old.
    let unseen = deliver(&setup.pop, &["unseen"]);
    setup.pop.refuse_to_send(&unseen[0]);
    setup.sync().await;
    assert_eq!(setup.pop.uidls(), [uidls[1].clone(), unseen[0].clone()]);
    assert_eq!(setup.inbox().await, ["new", "old"]);
}

/// A process that dies while it waits for `stall`: the runtime and everything on it is gone.
fn crash_while_polling(
    server: &FakeServer,
    directory: &Path,
    config: &AccountConfig,
    stall: Stall,
) {
    server.pop().stall_at(stall);
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    runtime.block_on(async {
        let engine = Arc::new(open(server, directory, config.clone()));
        let polling = Arc::clone(&engine);
        tokio::spawn(async move { polling.sync(&account_id()).await });
        server.pop().wait_until_stalled().await;
    });
    drop(runtime);
}

#[test]
fn a_crash_between_download_and_store_loses_nothing() {
    let directory = TempDir::new().unwrap();
    let server = FakeServer::new(PLAIN);
    let config = account(|server| server.leave_on_server = false);
    let uidls = deliver(&server.pop(), &["one", "two", "three"]);
    // Dies while the second message is on its way: the first is stored, nothing deleted.
    crash_while_polling(&server, directory.path(), &config, Stall::Retr(2));
    assert_eq!(server.pop().uidls(), uidls);
    assert_eq!(server.pop().retrieved(), 1);

    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let engine = open(&server, directory.path(), config);
        engine.sync(&account_id()).await.unwrap();
        assert_eq!(
            subjects(&engine, "INBOX").await,
            ["one", "three", "two"],
            "each message once"
        );
    });
    assert_eq!(
        server.pop().retrieved(),
        3,
        "the stored one is not fetched again"
    );
    assert_eq!(server.pop().uidls(), Vec::<String>::new());
}

#[test]
fn a_crash_before_quit_deletes_nothing_and_downloads_nothing_twice() {
    let directory = TempDir::new().unwrap();
    let server = FakeServer::new(PLAIN);
    let config = account(|server| server.leave_on_server = false);
    let uidls = deliver(&server.pop(), &["one", "two"]);
    // Everything stored and marked for deletion, but the session never ends with QUIT.
    crash_while_polling(&server, directory.path(), &config, Stall::Quit);
    assert_eq!(server.pop().uidls(), uidls);

    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let engine = open(&server, directory.path(), config);
        engine.sync(&account_id()).await.unwrap();
        assert_eq!(subjects(&engine, "INBOX").await, ["one", "two"]);
    });
    assert_eq!(server.pop().retrieved(), 2);
    assert_eq!(server.pop().uidls(), Vec::<String>::new());
}

#[tokio::test]
async fn an_unreachable_server_fails_the_poll_and_the_next_one_catches_up() {
    let setup = Setup::new(|server| server.leave_on_server = false);
    deliver(&setup.pop, &["one"]);
    setup.pop.set_offline(true);
    let error = setup.engine.sync(&account_id()).await.unwrap_err();
    assert!(matches!(error, Error::Pop(_)), "{error}");
    setup.pop.set_offline(false);
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["one"]);
}

/// Hands out what the user typed; a refused password is gone until typed anew (like the app).
#[derive(Default)]
struct Typed {
    password: Mutex<Option<String>>,
    refusals: Mutex<usize>,
}

impl Typed {
    fn set(&self, password: &str) {
        *self.password.lock().expect("lock") = Some(password.to_owned());
    }
}

impl PasswordSource for Typed {
    fn password(&self, account: &AccountId) -> Result<String, Error> {
        self.password
            .lock()
            .expect("lock")
            .clone()
            .ok_or(Error::Password {
                account: account.to_string(),
                reason: "the server refused it; type it again".to_owned(),
            })
    }

    fn rejected(&self, _account: &AccountId, password: &str) {
        let mut current = self.password.lock().expect("lock");
        if current.as_deref() == Some(password) {
            *current = None;
        }
        *self.refusals.lock().expect("lock") += 1;
    }
}

#[tokio::test]
async fn a_refused_password_is_not_tried_again_until_typed_anew() {
    let setup = Setup::new(|_| {});
    deliver(&setup.pop, &["one"]);
    let typed = Arc::new(Typed::default());
    typed.set("wrong");
    setup.pop.require_password("right", Arc::clone(&typed) as _);

    let error = setup.engine.sync(&account_id()).await.unwrap_err();
    assert!(matches!(error, Error::Pop(ref pop) if pop.is_authentication_failure()));
    assert_eq!(*typed.refusals.lock().unwrap(), 1);
    // Later polls do not log in at all.
    for _ in 0..3 {
        assert!(matches!(
            setup.engine.sync(&account_id()).await,
            Err(Error::Password { .. })
        ));
    }
    assert_eq!(setup.pop.logins(), 1);

    typed.set("right");
    setup.sync().await;
    assert_eq!(setup.pop.logins(), 2);
    assert_eq!(setup.inbox().await, ["one"]);
}

#[tokio::test]
async fn a_mailbox_in_use_keeps_the_password_and_is_retried() {
    let setup = Setup::new(|_| {});
    deliver(&setup.pop, &["one"]);
    let typed = Arc::new(Typed::default());
    typed.set("right");
    setup.pop.require_password("right", Arc::clone(&typed) as _);
    setup.pop.set_in_use(true);

    let error = setup.engine.sync(&account_id()).await.unwrap_err();
    assert!(
        matches!(error, Error::Pop(ref pop) if pop.is_transient()),
        "{error}"
    );
    assert_eq!(*typed.refusals.lock().unwrap(), 0);

    setup.pop.set_in_use(false);
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["one"]);
}

#[tokio::test]
async fn a_server_without_uidl_is_refused_with_a_clear_error() {
    let setup = Setup::new(|server| server.leave_on_server = false);
    let uidls = deliver(&setup.pop, &["one"]);
    setup.pop.drop_uidl_support();
    let error = setup.engine.sync(&account_id()).await.unwrap_err();
    assert!(matches!(error, Error::PopWithoutUidl));
    assert!(error.to_string().contains("UIDL"), "{error}");
    assert_eq!(setup.inbox().await, Vec::<String>::new());
    assert_eq!(setup.pop.uidls(), uidls);
}

#[tokio::test]
async fn mail_that_vanished_from_the_server_stays_here_and_is_not_fetched_again() {
    let setup = Setup::new(|server| server.delete_when_deleted_locally = true);
    let uidls = deliver(&setup.pop, &["one", "two"]);
    setup.sync().await;
    // Another client deleted "one"; message numbers shift.
    setup.pop.remove(&uidls[0]);
    deliver(&setup.pop, &["three"]);
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["one", "three", "two"]);
    assert_eq!(setup.pop.retrieved(), 3);

    // Deleting it here now touches nothing else on the server.
    let one = message(&setup.engine, "INBOX", "one").await;
    setup.engine.delete_message(one).await.unwrap();
    setup.sync().await;
    assert_eq!(setup.pop.uidls().len(), 2);
}

#[tokio::test]
async fn a_reused_uidl_after_our_own_deletion_is_new_mail() {
    let setup = Setup::new(|server| server.leave_on_server = false);
    let uidls = deliver(&setup.pop, &["first"]);
    setup.sync().await;
    assert_eq!(setup.pop.uidls(), Vec::<String>::new());
    // The server hands out the same unique id again (RFC 1939 only asks it not to).
    setup.pop.deliver_as(&uidls[0], &mail("second"));
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["first", "second"]);
    assert_eq!(setup.pop.uidls(), Vec::<String>::new());
}

#[tokio::test]
async fn a_reused_uidl_after_another_client_deleted_is_new_mail() {
    let setup = Setup::new(|server| server.delete_when_deleted_locally = true);
    let uidls = deliver(&setup.pop, &["first"]);
    setup.sync().await;
    let first = message(&setup.engine, "INBOX", "first").await;
    setup.engine.delete_message(first).await.unwrap();
    setup.pop.remove(&uidls[0]);
    setup.sync().await;
    setup.pop.deliver_as(&uidls[0], &mail("second"));
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["second"]);
    assert_eq!(setup.pop.uidls(), uidls, "never deleted unseen");
}

#[tokio::test]
async fn a_message_the_server_will_not_send_does_not_block_the_others() {
    let setup = Setup::new(|_| {});
    let uidls = deliver(&setup.pop, &["broken", "fine"]);
    setup.pop.refuse_to_send(&uidls[0]);
    let mut events = setup.engine.subscribe();
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["fine"]);
    let mut failures = 0;
    while let Ok(event) = events.try_recv() {
        if matches!(event, hermod_engine::EngineEvent::DownloadFailed { .. }) {
            failures += 1;
        }
    }
    assert_eq!(failures, 1);
}

const BIG: u64 = 300 * 1024 * 1024;

/// The `DownloadFailed` reasons among the events so far.
fn failures(
    events: &mut tokio::sync::broadcast::Receiver<hermod_engine::EngineEvent>,
) -> Vec<String> {
    let mut reasons = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let hermod_engine::EngineEvent::DownloadFailed { error, .. } = event {
            reasons.push(error);
        }
    }
    reasons
}

/// A message over the limit stays on the server and is listed in the Inbox once, by its
/// header (`TOP`), to download by hand.
#[tokio::test]
async fn a_message_over_the_limit_is_left_on_the_server_and_listed_once() {
    let setup = Setup::new(|_| {});
    setup.sync().await;
    let mut events = setup.engine.subscribe();
    let uidls = deliver(&setup.pop, &["before", "huge", "after"]);
    setup.pop.declare_size(&uidls[1], BIG);
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["after", "before", "huge"]);
    assert_eq!(
        setup.pop.retrieved(),
        2,
        "the big one is not even requested"
    );
    assert_eq!(setup.pop.tops(), 1);
    assert_eq!(failures(&mut events).len(), 0);
    let huge = message(&setup.engine, "INBOX", "huge").await;
    let shown = setup.engine.message(huge).await.unwrap();
    assert_eq!(shown.download_size, Some(BIG));
    assert_eq!(shown.from.as_deref(), Some("Alice <alice@example.org>"));

    deliver(&setup.pop, &["later"]);
    setup.sync().await;
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["after", "before", "huge", "later"]);
    assert_eq!(setup.pop.tops(), 1, "not listed again");
    assert_eq!(setup.pop.uidls().len(), 4, "never deleted");
}

/// Without `TOP`, the entry names the size.
#[tokio::test]
async fn a_message_over_the_limit_without_top_is_listed_by_its_size() {
    let setup = Setup::new(|_| {});
    setup.pop.drop_top_support();
    let uidls = deliver(&setup.pop, &["huge"]);
    setup.pop.declare_size(&uidls[0], BIG);
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["Message too large: 315 MB"]);
}

#[tokio::test]
async fn a_skipped_message_is_never_deleted_by_any_option() {
    for options in [
        (false, None, false),
        (true, Some(1), true),
        (true, None, true),
    ] {
        let setup = Setup::new(|server| {
            (server.leave_on_server, server.delete_after_days) = (options.0, options.1);
            server.delete_when_deleted_locally = options.2;
        });
        let uidls = deliver(&setup.pop, &["a", "huge", "b"]);
        setup.pop.declare_size(&uidls[1], BIG);
        setup.sync().await;
        // Everything is old enough, whatever the record says.
        let index =
            rusqlite::Connection::open(setup.directory.path().join("index.sqlite")).unwrap();
        index
            .execute("UPDATE pop_messages SET downloaded_at = downloaded_at - 9 * 86400 WHERE downloaded_at > 0", [])
            .unwrap();
        let trashed = message(&setup.engine, "INBOX", "a").await;
        setup.engine.delete_message(trashed).await.unwrap();
        setup.sync().await;
        setup.sync().await;
        assert!(setup.pop.uidls().contains(&uidls[1]), "{options:?}");
        assert_eq!(setup.inbox().await, ["b", "huge"], "{options:?}");
    }
}

#[tokio::test]
async fn an_under_reported_size_ends_the_poll_without_deleting_and_the_next_goes_on() {
    let setup = Setup::new(|server| server.leave_on_server = false);
    let mut events = setup.engine.subscribe();
    let uidls = deliver(&setup.pop, &["before", "liar", "after"]);
    setup.pop.overrun_at_retr(&uidls[1]);
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["before"]);
    assert_eq!(setup.pop.uidls(), uidls, "no QUIT, nothing deleted");

    setup.sync().await;
    assert_eq!(setup.inbox().await, ["after", "before", "liar"]);
    assert_eq!(
        setup.pop.uidls(),
        [uidls[1].clone()],
        "the liar stays, the rest goes"
    );
    assert_eq!(failures(&mut events).len(), 0);
}

/// How many `NewMail` events among the events so far.
fn announced(events: &mut tokio::sync::broadcast::Receiver<hermod_engine::EngineEvent>) -> usize {
    std::iter::from_fn(|| events.try_recv().ok())
        .filter(|event| matches!(event, hermod_engine::EngineEvent::NewMail { .. }))
        .count()
}

#[tokio::test]
async fn mail_stored_before_an_overrun_is_new_mail_of_that_poll() {
    let setup = Setup::new(|_| {});
    setup.sync().await;
    let mut events = setup.engine.subscribe();
    let uidls = deliver(&setup.pop, &["before", "liar", "after"]);
    setup.pop.overrun_at_retr(&uidls[1]);
    setup.sync().await;
    assert_eq!(announced(&mut events), 1, "before");
    setup.sync().await;
    assert_eq!(
        announced(&mut events),
        1,
        "after and liar, not before again"
    );
    assert_eq!(setup.inbox().await, ["after", "before", "liar"]);
}

/// Gone from the server, a skipped message frees its UIDL; its entry can no longer be
/// downloaded (not even as the new message under that UIDL).
#[tokio::test]
async fn a_skipped_message_gone_from_the_server_frees_its_uidl() {
    let setup = Setup::new(|_| {});
    let uidls = deliver(&setup.pop, &["huge"]);
    setup.pop.declare_size(&uidls[0], BIG);
    setup.sync().await;
    setup.pop.remove(&uidls[0]);
    setup.sync().await;
    setup.pop.deliver_as(&uidls[0], &mail("small"));
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["huge", "small"]);
    let huge = message(&setup.engine, "INBOX", "huge").await;
    let result = setup
        .engine
        .download_message(huge, TransferControl::new(|_| {}))
        .await;
    assert!(matches!(result, Err(Error::GoneFromServer)), "{result:?}");
    assert_eq!(setup.inbox().await, ["huge", "small"]);
}

#[tokio::test]
async fn a_skipped_message_does_not_disturb_the_new_mail_logic() {
    let setup = Setup::new(|_| {});
    setup.sync().await;
    let mut events = setup.engine.subscribe();
    let uidls = deliver(&setup.pop, &["huge"]);
    setup.pop.declare_size(&uidls[0], BIG);
    setup.sync().await;
    assert_eq!(announced(&mut events), 1, "the listed one");
    deliver(&setup.pop, &["fresh"]);
    setup.sync().await;
    assert_eq!(announced(&mut events), 1, "only the fresh mail");
    assert_eq!(setup.inbox().await, ["fresh", "huge"]);
}

#[tokio::test]
async fn local_changes_stay_local() {
    let setup = Setup::new(|_| {});
    let uidls = deliver(&setup.pop, &["flag", "archive", "trash", "purge"]);
    setup.sync().await;
    let engine = &setup.engine;

    let flagged = message(engine, "INBOX", "flag").await;
    engine.set_flag(flagged, "\\Seen", true).await.unwrap();
    let archived = message(engine, "INBOX", "archive").await;
    engine
        .move_message(
            archived,
            engine
                .mailbox_named(&account_id(), "Archive")
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let trashed = message(engine, "INBOX", "trash").await;
    engine.delete_message(trashed).await.unwrap();
    let purged = message(engine, "INBOX", "purge").await;
    engine.delete_message(purged).await.unwrap();
    engine.delete_message(purged).await.unwrap();

    assert_eq!(engine.pending_operations(&account_id()).await.unwrap(), 0);
    assert_eq!(engine.message(flagged).await.unwrap().flags, ["\\Seen"]);
    assert_eq!(subjects(engine, "INBOX").await, ["flag"]);
    assert_eq!(subjects(engine, "Archive").await, ["archive"]);
    assert_eq!(subjects(engine, "Trash").await, ["trash"]);
    assert_eq!(engine.search("purge", 10).await.unwrap().len(), 0);

    setup.sync().await;
    assert_eq!(setup.pop.uidls(), uidls, "the server is untouched");
    assert_eq!(
        setup.pop.retrieved(),
        4,
        "deleted mail is not fetched again"
    );
    assert_eq!(subjects(engine, "INBOX").await, ["flag"]);
}

#[tokio::test]
async fn local_archive_junk_and_delete_can_be_undone_in_the_window() {
    let directory = TempDir::new().expect("temp dir");
    let server = FakeServer::new(PLAIN);
    let pop = server.pop();
    let settings = EngineSettings {
        undo_window: std::time::Duration::from_hours(1),
        ..EngineSettings::default()
    };
    let engine = Engine::open(
        directory.path(),
        vec![account(|_| {})],
        FakeConnector(server.clone()),
        settings,
    )
    .expect("open engine");
    deliver(&pop, &["archive", "junk", "trash"]);
    engine.sync(&account_id()).await.unwrap();

    let archived = engine
        .archive_messages(&[message(&engine, "INBOX", "archive").await])
        .await
        .unwrap();
    let junked = engine
        .junk_messages(&[message(&engine, "INBOX", "junk").await])
        .await
        .unwrap();
    let trashed = engine
        .delete_messages(&[message(&engine, "INBOX", "trash").await])
        .await
        .unwrap();
    assert_eq!(subjects(&engine, "Archive").await, ["archive"]);
    assert_eq!(subjects(&engine, "Junk").await, ["junk"]);
    assert_eq!(subjects(&engine, "Trash").await, ["trash"]);
    assert_eq!(subjects(&engine, "INBOX").await, Vec::<String>::new());

    for action in [archived, junked, trashed] {
        engine.undo(action).await.unwrap();
    }
    assert_eq!(
        subjects(&engine, "INBOX").await,
        ["archive", "junk", "trash"]
    );
    assert!(matches!(
        engine.undo(archived).await,
        Err(Error::TooLateToUndo)
    ));
}

#[tokio::test]
async fn deleting_here_deletes_on_the_server_when_asked() {
    let setup = Setup::new(|server| server.delete_when_deleted_locally = true);
    let uidls = deliver(&setup.pop, &["keep", "archive", "trash", "purge"]);
    setup.sync().await;
    let engine = &setup.engine;
    let archived = message(engine, "INBOX", "archive").await;
    engine
        .move_message(
            archived,
            engine
                .mailbox_named(&account_id(), "Archive")
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let trashed = message(engine, "INBOX", "trash").await;
    engine.delete_message(trashed).await.unwrap();
    let purged = message(engine, "INBOX", "purge").await;
    engine.delete_message(purged).await.unwrap();
    engine.delete_message(purged).await.unwrap();

    setup.sync().await;
    assert_eq!(setup.pop.uidls(), [uidls[0].clone(), uidls[1].clone()]);
    assert_eq!(subjects(engine, "Trash").await, ["trash"]);
}

#[tokio::test]
async fn sent_mail_is_kept_in_the_local_sent_mailbox() {
    let setup = Setup::new(|_| {});
    deliver(&setup.pop, &["question"]);
    setup.sync().await;
    let question = message(&setup.engine, "INBOX", "question").await;
    let draft = Draft {
        to: vec![Mailbox {
            name: None,
            email: "alice@example.org".to_owned(),
        }],
        subject: "Re: question".to_owned(),
        body_markdown: "the answer".to_owned(),
        ..Draft::default()
    };
    let options = SendOptions {
        original: Some((question, hermod_mime::ReplyKind::Reply)),
        ..SendOptions::default()
    };
    setup
        .engine
        .send(&account_id(), draft, options)
        .await
        .unwrap();
    setup.sync().await;

    assert_eq!(setup.server.sent_mail().len(), 1);
    assert_eq!(subjects(&setup.engine, "Sent").await, ["Re: question"]);
    let sent = message(&setup.engine, "Sent", "Re: question").await;
    assert_eq!(setup.engine.message(sent).await.unwrap().flags, ["\\Seen"]);
    assert_eq!(
        setup.engine.message(question).await.unwrap().flags,
        ["\\Answered"]
    );
    assert_eq!(
        setup
            .engine
            .pending_operations(&account_id())
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn a_crash_after_sending_keeps_the_sent_copy_without_sending_again() {
    let setup = Setup::new(|_| {});
    setup.server.set_offline(true);
    let draft = Draft {
        to: vec![Mailbox {
            name: None,
            email: "alice@example.org".to_owned(),
        }],
        subject: "postcard".to_owned(),
        body_markdown: "hello".to_owned(),
        ..Draft::default()
    };
    setup
        .engine
        .send(&account_id(), draft, SendOptions::default())
        .await
        .unwrap();
    // The SMTP server took it, then the process died before the copy was kept in Sent.
    let index = rusqlite::Connection::open(setup.directory.path().join("index.sqlite")).unwrap();
    let changed = index
        .execute("UPDATE outbox SET state = 'sent'", [])
        .unwrap();
    assert_eq!(changed, 1);
    setup.server.set_offline(false);
    setup.sync().await;
    setup.sync().await;

    assert_eq!(setup.server.sent_mail().len(), 0, "not sent again");
    assert_eq!(subjects(&setup.engine, "Sent").await, ["postcard"]);
    assert_eq!(
        setup
            .engine
            .pending_operations(&account_id())
            .await
            .unwrap(),
        0
    );
}

/// Sends a reply to `original` from `from`.
async fn reply(engine: &Engine<FakeConnector>, from: &AccountId, original: MessageId) {
    let draft = Draft {
        to: vec![Mailbox {
            name: None,
            email: "alice@example.org".to_owned(),
        }],
        subject: "Re: hello".to_owned(),
        body_markdown: "hi".to_owned(),
        ..Draft::default()
    };
    let options = SendOptions {
        original: Some((original, hermod_mime::ReplyKind::Reply)),
        ..SendOptions::default()
    };
    engine
        .send(from, draft, options)
        .await
        .expect("queue the reply");
}

#[tokio::test]
async fn replies_across_imap_and_pop3_accounts_mark_the_original_in_its_own_account() {
    let directory = TempDir::new().unwrap();
    let server = FakeServer::new(PLAIN);
    let imap_uid = server.deliver("INBOX", &mail("imap"));
    deliver(&server.pop(), &["pop"]);
    let work = AccountId::new("work").unwrap();
    let mut imap = account(|_| {});
    imap.id = work.clone();
    imap.incoming = Incoming::Imap(ImapServer {
        host: "imap.example.org".to_owned(),
        port: 993,
        security: ConnectionSecurity::Tls,
        username: "me".to_owned(),
    });
    let engine = Engine::open(
        directory.path(),
        vec![account(|_| {}), imap],
        FakeConnector(server.clone()),
        EngineSettings::default(),
    )
    .unwrap();
    engine.sync(&account_id()).await.unwrap();
    engine.sync(&work).await.unwrap();
    let pop_original = message(&engine, "INBOX", "pop").await;
    let imap_original =
        MessageId(engine.messages_named(&work, "INBOX", 0, 10).await.unwrap()[0].id);

    reply(&engine, &work, pop_original).await;
    reply(&engine, &account_id(), imap_original).await;
    for _ in 0..2 {
        engine.sync(&account_id()).await.unwrap();
        engine.sync(&work).await.unwrap();
    }

    assert_eq!(server.sent_mail().len(), 2);
    assert_eq!(
        engine.message(pop_original).await.unwrap().flags,
        ["\\Answered"]
    );
    assert_eq!(engine.pending_operations(&account_id()).await.unwrap(), 0);
    assert_eq!(engine.pending_operations(&work).await.unwrap(), 0);
    assert_eq!(
        server.flags("INBOX", imap_uid),
        Some(vec!["\\Answered".to_owned()]),
        "the IMAP server heard of it"
    );
}

#[tokio::test]
async fn watching_polls_on_the_interval() {
    tokio::time::pause();
    let directory = TempDir::new().unwrap();
    let server = FakeServer::new(PLAIN);
    let engine = Engine::open(
        directory.path(),
        vec![account(|_| {})],
        FakeConnector(server.clone()),
        EngineSettings::default(),
    )
    .unwrap();
    let mut events = engine.subscribe();
    engine.watch(&account_id()).await.unwrap();
    deliver(&server.pop(), &["later"]);
    let interval = EngineSettings::default().poll_interval;
    for _ in 0..2 {
        tokio::time::sleep(interval).await;
    }
    while let Ok(event) = events.recv().await {
        if matches!(event, hermod_engine::EngineEvent::SyncFinished { .. }) {
            break;
        }
    }
    assert_eq!(subjects(&engine, "INBOX").await, ["later"]);
}

#[tokio::test]
async fn a_pop3_account_pointed_at_another_server_keeps_its_mail() {
    let setup = Setup::new(|_| {});
    deliver(&setup.pop, &["kept"]);
    setup.engine.sync(&account_id()).await.expect("sync");
    assert_eq!(subjects(&setup.engine, "INBOX").await, ["kept"]);

    let moved = account(|server| server.host = "pop.example.net".to_owned());
    setup.engine.update_account(moved).await.expect("update");
    // Maybe deleted on the old server already: the local mail is the only copy.
    assert_eq!(subjects(&setup.engine, "INBOX").await, ["kept"]);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_bulk_action_that_fails_for_one_message_changes_no_local_mail() {
    let directory = TempDir::new().unwrap();
    let server = FakeServer::new(PLAIN);
    server.deliver("INBOX", &mail("imap"));
    deliver(&server.pop(), &["pop"]);
    let work = AccountId::new("work").unwrap();
    let mut imap = account(|_| {});
    imap.id = work.clone();
    imap.incoming = Incoming::Imap(ImapServer {
        host: "imap.example.org".to_owned(),
        port: 993,
        security: ConnectionSecurity::Tls,
        username: "me".to_owned(),
    });
    let settings = EngineSettings {
        undo_window: std::time::Duration::from_hours(1),
        ..EngineSettings::default()
    };
    let engine = Engine::open(
        directory.path(),
        vec![account(|_| {}), imap],
        FakeConnector(server.clone()),
        settings,
    )
    .unwrap();
    engine.sync(&account_id()).await.unwrap();
    engine.sync(&work).await.unwrap();
    let pop = message(&engine, "INBOX", "pop").await;
    let imap = MessageId(engine.messages_named(&work, "INBOX", 0, 10).await.unwrap()[0].id);
    let archive = engine
        .mailbox_named(&account_id(), "Archive")
        .await
        .unwrap();

    // The IMAP account has no Archive, the id 9999 is stale, and a move cannot cross
    // accounts: each is refused before the POP3 message is touched.
    assert!(engine.archive_messages(&[pop, imap]).await.is_err());
    assert!(
        engine
            .delete_messages(&[pop, MessageId(9999)])
            .await
            .is_err()
    );
    assert!(engine.move_messages(&[pop, imap], archive).await.is_err());

    assert_eq!(subjects(&engine, "INBOX").await, ["pop"]);
    assert_eq!(subjects(&engine, "Trash").await, Vec::<String>::new());
    assert_eq!(engine.pending_operations(&work).await.unwrap(), 0);
}

#[tokio::test]
async fn the_delete_plan_names_what_cannot_be_undone_in_any_mailbox() {
    let directory = TempDir::new().unwrap();
    let server = FakeServer::new(PLAIN);
    server.deliver("INBOX", &mail("imap"));
    deliver(&server.pop(), &["inbox", "trash"]);
    let work = AccountId::new("work").unwrap();
    let mut imap = account(|_| {});
    imap.id = work.clone();
    imap.incoming = Incoming::Imap(ImapServer {
        host: "imap.example.org".to_owned(),
        port: 993,
        security: ConnectionSecurity::Tls,
        username: "me".to_owned(),
    });
    let settings = EngineSettings {
        undo_window: std::time::Duration::from_hours(1),
        ..EngineSettings::default()
    };
    let engine = Engine::open(
        directory.path(),
        vec![account(|_| {}), imap],
        FakeConnector(server.clone()),
        settings,
    )
    .unwrap();
    engine.sync(&account_id()).await.unwrap();
    engine.sync(&work).await.unwrap();
    let trashed = message(&engine, "INBOX", "trash").await;
    engine.delete_messages(&[trashed]).await.unwrap();
    let inbox = message(&engine, "INBOX", "inbox").await;
    // The IMAP account has no Trash: its mail goes for good, but held for the undo window.
    let imap = MessageId(engine.messages_named(&work, "INBOX", 0, 10).await.unwrap()[0].id);

    let plan = engine.delete_plan(&[inbox, trashed, imap]).await.unwrap();
    assert_eq!(
        plan,
        hermod_engine::DeletePlan {
            for_good: 2,
            irreversible: 1
        }
    );
    assert_eq!(
        engine.delete_plan(&[inbox]).await.unwrap(),
        hermod_engine::DeletePlan::default()
    );
}

/// What a download by hand reported: its progress, in order.
fn recorded() -> (
    TransferControl,
    Arc<Mutex<Vec<hermod_protocol::TransferProgress>>>,
) {
    let progress = Arc::new(Mutex::new(Vec::new()));
    let control = TransferControl::new({
        let progress = Arc::clone(&progress);
        move |step| progress.lock().expect("progress").push(step)
    });
    (control, progress)
}

/// A large mail with a body of `bytes` bytes.
fn large_mail(subject: &str, bytes: usize) -> Vec<u8> {
    let mut raw = mail(subject);
    raw.extend("0123456789abcdef\r\n".repeat(bytes / 18).bytes());
    raw
}

/// The engine of a POP3 account that downloads mail of up to `limit` bytes by itself.
fn limited(options: impl FnOnce(&mut PopServer), limit: u64) -> Setup {
    let directory = TempDir::new().expect("temp dir");
    let server = FakeServer::new(PLAIN);
    let pop = server.pop();
    let settings = EngineSettings {
        download_limits: hermod_engine::DownloadLimits {
            pop: limit,
            ..hermod_engine::DownloadLimits::default()
        },
        ..EngineSettings::default()
    };
    let engine = Engine::open(
        directory.path(),
        vec![account(options)],
        FakeConnector(server.clone()),
        settings,
    )
    .expect("open engine");
    Setup {
        directory,
        server,
        pop,
        engine,
    }
}

/// A listed message is downloaded by hand while the server has it, streamed in pieces, and
/// stored like any download: whole, searchable, and deleted on the server as the options say.
#[tokio::test]
async fn a_listed_message_is_downloaded_by_hand_in_pieces_then_deleted_per_the_options() {
    let setup = limited(|server| server.leave_on_server = false, 10_000);
    let raw = large_mail("huge", 300_000);
    let uidl = setup.pop.deliver(&raw);
    deliver(&setup.pop, &["small"]);
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["huge", "small"]);
    assert_eq!(
        setup.pop.uidls(),
        std::slice::from_ref(&uidl),
        "only the small one went"
    );
    let huge = message(&setup.engine, "INBOX", "huge").await;

    let (control, progress) = recorded();
    setup.engine.download_message(huge, control).await.unwrap();
    let (streams, largest) = setup.pop.streamed();
    assert_eq!(streams, 1);
    assert!(largest <= 64 * 1024, "{largest}");
    let progress = progress.lock().unwrap().clone();
    assert!(progress.len() > 4, "{}", progress.len());
    assert_eq!(progress.last().unwrap().done, raw.len() as u64);

    let shown = setup.engine.message(huge).await.unwrap();
    assert_eq!(shown.download_size, None);
    assert!(shown.body_text.starts_with("all about huge"));
    let saved = setup.directory.path().join("huge.eml");
    setup
        .engine
        .save_message(huge, saved.clone())
        .await
        .unwrap();
    assert_eq!(std::fs::read(&saved).unwrap(), raw);
    assert!(setup.pop.uidls().is_empty(), "deleted once stored");
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["huge", "small"]);
    let downloads = setup.directory.path().join("blobs").join("downloads");
    assert_eq!(std::fs::read_dir(downloads).unwrap().count(), 0);
}

/// A server whose `LIST` gave a far smaller size than it then sends is stopped once it sent
/// more than that and the free-space margin: its `LIST` decided how much room the download
/// needs on the disk.
#[tokio::test]
async fn a_download_by_hand_far_beyond_its_listed_size_is_stopped() {
    // The options would delete it once downloaded: the stopped connection must not commit it.
    let setup = limited(|server| server.leave_on_server = false, 10_000);
    let raw = large_mail("huge", 130 * 1024 * 1024);
    let uidl = setup.pop.deliver(&raw);
    setup.pop.declare_size(&uidl, 20_000);
    setup.sync().await;
    let huge = message(&setup.engine, "INBOX", "huge").await;

    let result = setup
        .engine
        .download_message(huge, TransferControl::new(|_| {}))
        .await;
    assert!(
        matches!(
            result,
            Err(Error::WrongSize {
                announced: 20_000,
                received,
            }) if received < raw.len() as u64
        ),
        "{result:?}"
    );
    let shown = setup.engine.message(huge).await.unwrap();
    assert!(shown.download_size.is_some());
    assert_eq!(setup.pop.uidls(), [uidl]);
    let downloads = setup.directory.path().join("blobs").join("downloads");
    assert_eq!(std::fs::read_dir(downloads).unwrap().count(), 0);
}

/// A `LIST` size beyond any message is listed by its header like any too large message,
/// without failing the poll, and refused for a download by hand before anything is fetched.
#[tokio::test]
async fn a_listed_size_beyond_any_message_is_too_large_to_download() {
    let setup = limited(|_| {}, 10_000);
    let uidl = setup.pop.deliver(&large_mail("huge", 30_000));
    setup.pop.declare_size(&uidl, u64::MAX);
    deliver(&setup.pop, &["small"]);
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["huge", "small"]);
    let huge = message(&setup.engine, "INBOX", "huge").await;

    let retrieved = setup.pop.retrieved();
    let result = setup
        .engine
        .download_message(huge, TransferControl::new(|_| {}))
        .await;
    assert!(
        matches!(result, Err(Error::TooLargeToDownload(_))),
        "{result:?}"
    );
    assert_eq!(setup.pop.retrieved(), retrieved);
    assert!(setup.pop.uidls().contains(&uidl));
}

/// Left on the server by the options, a message downloaded by hand stays there.
#[tokio::test]
async fn a_message_downloaded_by_hand_stays_on_the_server_if_the_options_say_so() {
    let setup = limited(|_| {}, 10_000);
    let uidl = setup.pop.deliver(&large_mail("huge", 30_000));
    setup.sync().await;
    let huge = message(&setup.engine, "INBOX", "huge").await;
    setup
        .engine
        .download_message(huge, TransferControl::new(|_| {}))
        .await
        .unwrap();
    assert_eq!(setup.pop.uidls(), [uidl]);
    setup.sync().await;
    assert_eq!(setup.inbox().await, ["huge"], "not downloaded again");
}

/// A cancelled download leaves the entry as it was, and the message on the server.
#[tokio::test]
async fn a_cancelled_download_by_hand_changes_nothing() {
    let setup = limited(|server| server.leave_on_server = false, 10_000);
    let uidl = setup.pop.deliver(&large_mail("huge", 300_000));
    setup.sync().await;
    let huge = message(&setup.engine, "INBOX", "huge").await;
    setup
        .pop
        .set_piece_delay(std::time::Duration::from_millis(20));
    let started = Arc::new(tokio::sync::Notify::new());
    let control = TransferControl::new({
        let started = Arc::clone(&started);
        move |_| started.notify_one()
    });
    let (result, ()) = tokio::join!(
        setup.engine.download_message(huge, control.clone()),
        async {
            started.notified().await;
            control.cancel();
        }
    );
    assert!(
        matches!(result, Err(Error::DownloadCancelled)),
        "{result:?}"
    );
    let shown = setup.engine.message(huge).await.unwrap();
    assert!(shown.download_size.is_some());
    assert_eq!(setup.pop.uidls(), [uidl]);
    let downloads = setup.directory.path().join("blobs").join("downloads");
    assert_eq!(std::fs::read_dir(downloads).unwrap().count(), 0);
}

/// Deleted here for good while its download runs, the entry is dismissed: the download is not
/// stored, and the server keeps the message whatever the options say.
#[tokio::test]
async fn a_download_by_hand_of_a_dismissed_entry_deletes_nothing() {
    let setup = limited(|server| server.leave_on_server = false, 10_000);
    let uidl = setup.pop.deliver(&large_mail("huge", 300_000));
    setup.sync().await;
    let huge = message(&setup.engine, "INBOX", "huge").await;
    setup
        .pop
        .set_piece_delay(std::time::Duration::from_millis(20));
    let started = Arc::new(tokio::sync::Notify::new());
    let control = TransferControl::new({
        let started = Arc::clone(&started);
        move |_| started.notify_one()
    });
    let (result, ()) = tokio::join!(setup.engine.download_message(huge, control), async {
        started.notified().await;
        setup.engine.delete_message(huge).await.unwrap();
        setup.engine.delete_message(huge).await.unwrap();
    });
    // Nothing to store it in: either way, nothing is stored.
    assert!(
        !matches!(result, Err(Error::DownloadCancelled)),
        "{result:?}"
    );
    assert_eq!(setup.pop.uidls(), [uidl]);
    setup.sync().await;
    assert_eq!(setup.inbox().await, Vec::<String>::new());
}

/// The blob file whose bytes are `raw`.
fn blob_of(directory: &Path, raw: &[u8]) -> std::path::PathBuf {
    std::fs::read_dir(directory.join("blobs"))
        .expect("blobs")
        .flat_map(|shard| std::fs::read_dir(shard.expect("shard").path()).expect("shard"))
        .map(|blob| blob.expect("blob").path())
        .find(|path| std::fs::read(path).is_ok_and(|bytes| bytes == raw))
        .expect("the blob")
}

/// A message too large to read into memory (mail downloaded by hand reaches 2 GiB) is never
/// read whole: the reader shows its start, saving it streams it, and the domain check skips it.
#[tokio::test]
async fn a_message_too_large_to_read_whole_is_shown_by_its_start() {
    let setup = limited(|_| {}, 10_000);
    let raw = large_mail("huge", 30_000);
    setup.pop.deliver(&raw);
    setup.sync().await;
    let huge = message(&setup.engine, "INBOX", "huge").await;
    setup
        .engine
        .download_message(huge, TransferControl::new(|_| {}))
        .await
        .unwrap();
    // Past the limit, sparse (no disk space taken): read whole, it would not match its hash.
    let blob = blob_of(setup.directory.path(), &raw);
    let size = hermod_store::MAX_WHOLE_READ + 1;
    std::fs::OpenOptions::new()
        .write(true)
        .open(&blob)
        .unwrap()
        .set_len(size)
        .unwrap();

    let shown = setup.engine.message(huge).await.unwrap();
    assert!(shown.body_text.starts_with("all about huge"));
    setup.engine.verify_domain(huge).await.unwrap();
    let saved = setup.directory.path().join("huge.eml");
    setup
        .engine
        .save_message(huge, saved.clone())
        .await
        .unwrap();
    assert_eq!(std::fs::metadata(&saved).unwrap().len(), size);
}

/// The download must be the listed message: another one under its UIDL is refused.
#[tokio::test]
async fn a_download_by_hand_takes_only_the_listed_message() {
    let setup = limited(|_| {}, 10_000);
    let uidl = setup.pop.deliver(&large_mail("huge", 30_000));
    setup.sync().await;
    let huge = message(&setup.engine, "INBOX", "huge").await;
    setup.pop.remove(&uidl);
    setup.pop.deliver_as(&uidl, &large_mail("other", 30_000));
    let result = setup
        .engine
        .download_message(huge, TransferControl::new(|_| {}))
        .await;
    assert!(matches!(result, Err(Error::OtherMessage(_))), "{result:?}");
    assert!(
        setup
            .engine
            .message(huge)
            .await
            .unwrap()
            .download_size
            .is_some()
    );
}

/// Gone from the server before the next poll, it says so and leaves the entry.
#[tokio::test]
async fn a_download_by_hand_of_a_message_gone_from_the_server_says_so() {
    let setup = limited(|_| {}, 10_000);
    let uidl = setup.pop.deliver(&large_mail("huge", 30_000));
    setup.sync().await;
    let huge = message(&setup.engine, "INBOX", "huge").await;
    setup.pop.remove(&uidl);
    let result = setup
        .engine
        .download_message(huge, TransferControl::new(|_| {}))
        .await;
    assert!(matches!(result, Err(Error::GoneFromServer)), "{result:?}");
    assert_eq!(setup.inbox().await, ["huge"]);
}

#[tokio::test]
async fn a_local_folder_is_deleted_with_the_folders_inside_and_their_mail_goes_to_trash() {
    let setup = Setup::new(|_| {});
    let uidls = deliver(&setup.pop, &["top", "deep"]);
    setup.sync().await;
    let engine = &setup.engine;
    let projects = engine
        .create_mailbox(&account_id(), None, "Projects")
        .await
        .unwrap();
    let year = engine
        .create_mailbox(&account_id(), Some(projects), "2027")
        .await
        .unwrap();
    let quarter = engine
        .create_mailbox(&account_id(), Some(year), "Q1")
        .await
        .unwrap();
    let top = message(engine, "INBOX", "top").await;
    engine.move_message(top, projects).await.unwrap();
    let deep = message(engine, "INBOX", "deep").await;
    engine.move_message(deep, quarter).await.unwrap();

    engine.delete_mailbox(projects).await.unwrap();
    let names: Vec<String> = engine
        .mailboxes(&account_id())
        .await
        .unwrap()
        .into_iter()
        .map(|mailbox| mailbox.name)
        .collect();
    assert!(
        !names.iter().any(|name| name.starts_with("Projects")),
        "{names:?}"
    );
    assert_eq!(subjects(engine, "Trash").await, ["deep", "top"]);
    assert_eq!(engine.pending_operations(&account_id()).await.unwrap(), 0);
    setup.sync().await;
    assert_eq!(setup.pop.uidls(), uidls, "the server is untouched");
}

#[tokio::test]
async fn the_local_inbox_and_trash_are_not_deleted() {
    let setup = Setup::new(|_| {});
    let engine = &setup.engine;
    let trash = engine.mailbox_named(&account_id(), "Trash").await.unwrap();
    assert!(matches!(
        engine.delete_mailbox(trash).await,
        Err(Error::Folder(_))
    ));
    let inbox = engine.mailbox_named(&account_id(), "INBOX").await.unwrap();
    assert!(matches!(
        engine.delete_mailbox(inbox).await,
        Err(Error::Folder(_))
    ));
}
