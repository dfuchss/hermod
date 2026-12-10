//! The contacts of DAV accounts against the in-process fake DAV server through the real CardDAV
//! backend: initial and incremental sync, deletions, an invalidated sync token, a server
//! without `sync-collection`, unreadable vCards, changes guarded by the version, a refused
//! password, and the recipient suggestions of the compose window.

use hermod_engine::fake::{FakeConnector, FakeDavServer, FakeServer, QRESYNC};
use hermod_engine::{
    AccountConfig, AccountId, AddressBookId, BackendError, ConnectionSecurity, DavAccountConfig,
    Engine, EngineEvent, EngineSettings, Error, ImapServer, Incoming, ItemCounts, PasswordSource,
    SuggestionSource,
};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

fn cloud() -> AccountId {
    AccountId::new("cloud").expect("account id")
}

fn vcard(uid: &str, name: &str, email: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\nEMAIL:{email}\r\nEND:VCARD\r\n"
    )
}

/// Hands out what the user typed; a refused password is gone until typed anew.
struct Typed(Mutex<Option<String>>, Mutex<usize>);

impl Typed {
    fn new(password: &str) -> Arc<Self> {
        Arc::new(Self(Mutex::new(Some(password.to_owned())), Mutex::new(0)))
    }
}

impl PasswordSource for Typed {
    fn password(&self, account: &AccountId) -> Result<String, Error> {
        self.0.lock().expect("lock").clone().ok_or(Error::Password {
            account: account.to_string(),
            reason: "refused; type it again".to_owned(),
        })
    }

    fn rejected(&self, _account: &AccountId, password: &str) {
        let mut current = self.0.lock().expect("lock");
        if current.as_deref() == Some(password) {
            *current = None;
        }
        *self.1.lock().expect("lock") += 1;
    }
}

struct Setup {
    _directory: TempDir,
    dav: FakeDavServer,
    mail: FakeServer,
    book: String,
    engine: Engine<FakeConnector>,
}

impl Setup {
    async fn new() -> Self {
        Self::with_password(Typed::new("secret")).await
    }

    async fn with_password(passwords: Arc<Typed>) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let dav = FakeDavServer::start("ada", "secret").await;
        let book = format!("{HOME}contacts/");
        let mail = FakeServer::new(QRESYNC);
        mail.set_dav_passwords(passwords);
        let contacts = DavAccountConfig {
            id: cloud(),
            url: dav.url(),
            username: "ada".to_owned(),
            contacts: true,
            calendars: false,
            insecure_plain_loopback: false,
        };
        let engine = Engine::open(
            directory.path(),
            vec![mail_account()],
            FakeConnector(mail.clone()),
            EngineSettings::default(),
        )
        .expect("open engine")
        .with_dav_accounts(vec![contacts])
        .expect("contacts accounts");
        Self {
            _directory: directory,
            dav,
            mail,
            book,
            engine,
        }
    }

    fn put(&self, name: &str, card: &str) -> String {
        self.dav.put(&self.book, name, card)
    }

    /// Syncs and returns the counts of the default address book.
    async fn sync(&self) -> ItemCounts {
        let mut events = self.engine.subscribe();
        self.engine.sync_dav(&cloud()).await.expect("sync");
        let mut counts = None;
        while let Ok(event) = events.try_recv() {
            if let EngineEvent::ContactsSynced {
                address_book,
                counts: synced,
                ..
            } = event
                && address_book == "Contacts"
            {
                counts = Some(synced);
            }
        }
        counts.expect("the address book was synced")
    }

    async fn emails(&self, query: &str) -> Vec<String> {
        let mut emails: Vec<String> = self
            .engine
            .search_contacts(query, 20)
            .await
            .expect("search")
            .into_iter()
            .map(|found| found.email)
            .collect();
        emails.sort();
        emails
    }

    async fn book_id(&self) -> AddressBookId {
        let accounts = self.engine.dav_accounts().await.expect("accounts");
        AddressBookId(accounts[0].address_books[0].id)
    }
}

/// The fake server's address book home of the user `ada`.
const HOME: &str = "/remote.php/dav/addressbooks/users/ada/";

fn mail_account() -> AccountConfig {
    AccountConfig {
        id: AccountId::new("work").expect("account id"),
        incoming: Incoming::Imap(ImapServer {
            host: "imap.example.invalid".to_owned(),
            port: 993,
            security: ConnectionSecurity::Tls,
            username: "me".to_owned(),
        }),
        smtp: None,
        sender: None,
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
    }
}

fn counts(changed: u32, removed: u32, skipped: u32, reset: bool) -> ItemCounts {
    ItemCounts {
        changed,
        removed,
        skipped,
        reset,
    }
}

#[tokio::test]
async fn the_first_sync_discovers_the_address_books_and_stores_every_contact() {
    let setup = Setup::new().await;
    setup.put("ann.vcf", &vcard("ann", "Ann Arbor", "ann@example.invalid"));
    setup.put(
        "bob.vcf",
        &vcard("bob", "Bob Builder", "bob@example.invalid"),
    );
    setup.dav.add_address_book("work", "Work");
    assert_eq!(setup.sync().await, counts(2, 0, 0, false));

    let accounts = setup.engine.dav_accounts().await.expect("accounts");
    let books: Vec<(String, u64)> = accounts[0]
        .address_books
        .iter()
        .map(|book| (book.name.clone(), book.contact_count))
        .collect();
    assert_eq!(
        books,
        vec![("Contacts".to_owned(), 2), ("Work".to_owned(), 0)]
    );
    assert_eq!(setup.emails("arb").await, vec!["ann@example.invalid"]);
}

#[tokio::test]
async fn later_syncs_fetch_only_what_changed_and_drop_what_was_deleted() {
    let setup = Setup::new().await;
    setup.put("ann.vcf", &vcard("ann", "Ann", "ann@example.invalid"));
    let bob = setup.put("bob.vcf", &vcard("bob", "Bob", "bob@example.invalid"));
    setup.put("cid.vcf", &vcard("cid", "Cid", "cid@example.invalid"));
    setup.sync().await;

    setup.put("ann.vcf", &vcard("ann", "Ann", "ann@new.example.invalid"));
    setup.dav.remove(&bob);
    setup.put("dee.vcf", &vcard("dee", "Dee", "dee@example.invalid"));
    assert_eq!(setup.sync().await, counts(2, 1, 0, false));
    assert_eq!(setup.emails("ann").await, vec!["ann@new.example.invalid"]);
    assert_eq!(setup.emails("bob").await, Vec::<String>::new());
    assert_eq!(setup.emails("dee").await, vec!["dee@example.invalid"]);

    // Nothing changed: nothing is fetched.
    assert_eq!(setup.sync().await, counts(0, 0, 0, false));
}

#[tokio::test]
async fn an_invalidated_sync_token_leads_to_a_full_comparison() {
    let setup = Setup::new().await;
    setup.put("ann.vcf", &vcard("ann", "Ann", "ann@example.invalid"));
    let bob = setup.put("bob.vcf", &vcard("bob", "Bob", "bob@example.invalid"));
    setup.sync().await;

    setup.dav.invalidate_sync_tokens();
    setup.dav.remove(&bob);
    setup.put("cid.vcf", &vcard("cid", "Cid", "cid@example.invalid"));
    // Only the new contact is fetched; the unchanged one keeps its version.
    assert_eq!(setup.sync().await, counts(1, 1, 0, true));
    assert_eq!(
        setup.emails("example").await,
        vec!["ann@example.invalid", "cid@example.invalid"]
    );
    assert_eq!(setup.sync().await, counts(0, 0, 0, false));
}

#[tokio::test]
async fn a_token_refused_without_a_reason_leads_to_one_full_comparison() {
    let setup = Setup::new().await;
    setup.dav.set_bare_token_refusal(true);
    setup.put("ann.vcf", &vcard("ann", "Ann", "ann@example.invalid"));
    setup.sync().await;

    setup.dav.invalidate_sync_tokens();
    setup.put("bob.vcf", &vcard("bob", "Bob", "bob@example.invalid"));
    assert_eq!(setup.sync().await, counts(1, 0, 0, true));
    let reports = |requests: Vec<String>| {
        requests
            .iter()
            .filter(|request| request.ends_with("sync-collection"))
            .count()
    };
    let before = reports(setup.dav.requests());
    // The new token works: no more resets.
    assert_eq!(setup.sync().await, counts(0, 0, 0, false));
    assert_eq!(reports(setup.dav.requests()), before + 1);
}

#[tokio::test]
async fn without_sync_collection_the_etags_are_compared() {
    let setup = Setup::new().await;
    setup.dav.set_sync_collection(false);
    setup.put("ann.vcf", &vcard("ann", "Ann", "ann@example.invalid"));
    let bob = setup.put("bob.vcf", &vcard("bob", "Bob", "bob@example.invalid"));
    assert_eq!(setup.sync().await, counts(2, 0, 0, false));

    setup.put("ann.vcf", &vcard("ann", "Ann", "ann@new.example.invalid"));
    setup.dav.remove(&bob);
    assert_eq!(setup.sync().await, counts(1, 1, 0, false));
    assert_eq!(
        setup.emails("example").await,
        vec!["ann@new.example.invalid"]
    );
    assert_eq!(setup.sync().await, counts(0, 0, 0, false));
    assert!(
        !setup
            .dav
            .requests()
            .iter()
            .any(|request| request.ends_with("sync-collection"))
    );
}

#[tokio::test]
async fn an_unreadable_vcard_is_skipped_without_failing_the_sync() {
    let setup = Setup::new().await;
    setup.put("ann.vcf", &vcard("ann", "Ann", "ann@example.invalid"));
    setup.put("broken.vcf", "this is no vCard at all");
    assert_eq!(setup.sync().await, counts(2, 0, 1, false));
    assert_eq!(setup.emails("ann").await, vec!["ann@example.invalid"]);
    // It is stored, so it is not fetched again and again.
    assert_eq!(setup.sync().await, counts(0, 0, 0, false));
}

#[tokio::test]
async fn an_address_book_deleted_on_the_server_goes_with_its_contacts() {
    let setup = Setup::new().await;
    let work = setup.dav.add_address_book("work", "Work");
    setup.dav.put(
        &work,
        "ann.vcf",
        &vcard("ann", "Ann", "ann@work.example.invalid"),
    );
    setup.sync().await;
    assert_eq!(setup.emails("ann").await, vec!["ann@work.example.invalid"]);
    setup.dav.remove_collection(&work);
    setup.sync().await;
    assert_eq!(setup.emails("ann").await, Vec::<String>::new());
}

#[tokio::test]
async fn a_failing_address_book_does_not_stop_the_others() {
    let setup = Setup::new().await;
    let broken = setup.dav.add_address_book("broken", "Broken");
    setup.dav.put(
        &broken,
        "eve.vcf",
        &vcard("eve", "Eve", "eve@example.invalid"),
    );
    let work = setup.dav.add_address_book("work", "Work");
    setup.dav.put(
        &work,
        "ann.vcf",
        &vcard("ann", "Ann", "ann@work.example.invalid"),
    );
    setup.put("bob.vcf", &vcard("bob", "Bob", "bob@example.invalid"));
    setup
        .dav
        .refuse_reports(&broken, http::StatusCode::INTERNAL_SERVER_ERROR);

    let mut events = setup.engine.subscribe();
    let error = setup.engine.sync_dav(&cloud()).await.unwrap_err();
    assert!(
        matches!(&error, Error::CollectionsFailed { names, .. } if names == "Broken"),
        "{error}"
    );
    let mut failed = Vec::new();
    let mut account_failed = false;
    while let Ok(event) = events.try_recv() {
        match event {
            EngineEvent::CollectionSyncFailed { collection, .. } => failed.push(collection),
            EngineEvent::DavSyncFailed { .. } => account_failed = true,
            _ => {}
        }
    }
    assert_eq!(failed, vec!["Broken".to_owned()]);
    assert!(account_failed);
    assert_eq!(setup.emails("ann").await, vec!["ann@work.example.invalid"]);
    assert_eq!(setup.emails("bob").await, vec!["bob@example.invalid"]);
    assert_eq!(setup.emails("eve").await, Vec::<String>::new());

    // Once it answers again, the next sync catches up.
    setup.dav.accept_reports(&broken);
    setup.engine.sync_dav(&cloud()).await.expect("sync");
    assert_eq!(setup.emails("eve").await, vec!["eve@example.invalid"]);
}

#[tokio::test]
async fn saving_and_deleting_contacts_is_guarded_by_the_stored_version() {
    let setup = Setup::new().await;
    setup.sync().await;
    let book = setup.book_id().await;
    let created = setup
        .engine
        .save_contact(
            book,
            None,
            vcard("urn:uuid:eve", "Eve", "eve@example.invalid"),
        )
        .await
        .expect("create");
    assert_eq!(setup.emails("eve").await, vec!["eve@example.invalid"]);
    let href = setup
        .engine
        .contact(created)
        .await
        .expect("stored")
        .remote_id;
    assert!(
        setup
            .dav
            .data(&href)
            .expect("on the server")
            .contains("FN:Eve")
    );
    // The sync sees its own change as nothing new.
    assert_eq!(setup.sync().await, counts(0, 0, 0, false));

    // Someone else changes it: the stored version no longer saves or deletes it.
    setup.dav.put(
        &setup.book,
        href.rsplit('/').next().expect("file name"),
        &vcard("urn:uuid:eve", "Eve (theirs)", "eve@example.invalid"),
    );
    let mine = vcard("urn:uuid:eve", "Eve (mine)", "eve@mine.example.invalid");
    let conflict = setup
        .engine
        .save_contact(book, Some(created), mine.clone())
        .await
        .unwrap_err();
    assert!(
        matches!(conflict, Error::Backend(BackendError::Conflict)),
        "{conflict}"
    );
    assert!(matches!(
        setup.engine.delete_contact(created).await,
        Err(Error::Backend(BackendError::Conflict))
    ));

    // After a sync the change is based on their version and goes through.
    setup.sync().await;
    setup
        .engine
        .save_contact(book, Some(created), mine)
        .await
        .expect("save");
    assert!(setup.dav.data(&href).expect("kept").contains("Eve (mine)"));
    assert_eq!(setup.emails("eve").await, vec!["eve@mine.example.invalid"]);
    setup.engine.delete_contact(created).await.expect("delete");
    assert_eq!(setup.dav.data(&href), None);
    assert_eq!(setup.emails("eve").await, Vec::<String>::new());
}

#[tokio::test]
async fn a_new_contact_needs_a_uid_and_a_readable_vcard() {
    let setup = Setup::new().await;
    setup.sync().await;
    let book = setup.book_id().await;
    let no_uid = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Nobody\r\nEND:VCARD\r\n".to_owned();
    assert!(matches!(
        setup.engine.save_contact(book, None, no_uid).await,
        Err(Error::InvalidContact(_))
    ));
    assert!(matches!(
        setup
            .engine
            .save_contact(book, None, "nonsense".to_owned())
            .await,
        Err(Error::InvalidContact(_))
    ));
    assert_eq!(setup.dav.hrefs(&setup.book), Vec::<String>::new());
}

#[tokio::test]
async fn a_refused_password_is_reported_and_not_tried_again() {
    let typed = Typed::new("wrong");
    let setup = Setup::with_password(Arc::clone(&typed)).await;
    let error = setup.engine.sync_dav(&cloud()).await.unwrap_err();
    assert!(
        matches!(error, Error::Backend(BackendError::Unauthorized)),
        "{error}"
    );
    assert_eq!(*typed.1.lock().expect("lock"), 1);
    let requests = setup.dav.requests().len();
    assert!(matches!(
        setup.engine.sync_dav(&cloud()).await,
        Err(Error::Password { .. })
    ));
    assert_eq!(setup.dav.requests().len(), requests);
}

#[tokio::test]
async fn suggestions_come_from_contacts_first_then_from_stored_mail() {
    let setup = Setup::new().await;
    setup.put(
        "grace.vcf",
        &vcard("grace", "Grace Hopper", "grace@navy.example.invalid"),
    );
    // The same person once more (e.g. imported twice): suggested once.
    setup.put(
        "grace-copy.vcf",
        &vcard("grace-copy", "Grace Hopper", "grace@navy.example.invalid"),
    );
    setup.sync().await;
    setup.mail.deliver(
        "INBOX",
        b"From: Grace Brewster <gb@cobol.example.invalid>\r\n\
          To: me@example.invalid, Grace Hopper <grace@navy.example.invalid>\r\n\
          Cc: Alan <alan@example.invalid>\r\nSubject: compilers\r\n\r\nhello\r\n",
    );
    setup
        .engine
        .sync(&AccountId::new("work").expect("id"))
        .await
        .expect("mail sync");

    let suggestions = setup
        .engine
        .recipient_suggestions("gra", 10)
        .await
        .expect("suggestions");
    let listed: Vec<(&str, SuggestionSource)> = suggestions
        .iter()
        .map(|suggestion| (suggestion.email.as_str(), suggestion.source))
        .collect();
    assert_eq!(
        listed,
        vec![
            ("grace@navy.example.invalid", SuggestionSource::Contact),
            ("gb@cobol.example.invalid", SuggestionSource::Mail),
        ]
    );
    assert_eq!(suggestions[1].name.as_deref(), Some("Grace Brewster"));
    let alan = setup
        .engine
        .recipient_suggestions("alan", 10)
        .await
        .expect("suggestions");
    assert_eq!(alan.len(), 1);
    assert_eq!(alan[0].email, "alan@example.invalid");
}

#[tokio::test]
async fn contacts_account_ids_must_be_unique_in_the_accounts_file() {
    let directory = TempDir::new().expect("temp dir");
    let account = |url: &str| DavAccountConfig {
        id: cloud(),
        url: url.to_owned(),
        username: "ada".to_owned(),
        contacts: true,
        calendars: true,
        insecure_plain_loopback: false,
    };
    let opened = Engine::open(
        directory.path(),
        Vec::new(),
        FakeConnector(FakeServer::new(QRESYNC)),
        EngineSettings::default(),
    )
    .expect("open engine")
    .with_dav_accounts(vec![
        account("https://one.example.invalid/"),
        account("https://two.example.invalid/"),
    ]);
    assert!(
        matches!(opened, Err(Error::DuplicateAccount(ref id)) if id == "cloud"),
        "{:?}",
        opened.err()
    );
}
