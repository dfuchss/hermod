//! The Local address book: always there (also without a DAV account), its contacts saved and
//! deleted here without any queue, found by the recipient suggestions and by address, the
//! default address book when chosen or when no DAV address book can take new contacts, and
//! moves between it and the address books of a DAV account (against a fake DAV server): to the
//! server the Local contact stays (hidden) until the server has the copy, from the server the
//! Local copy is made at once and the original deleted through the queue.

use hermod_engine::fake::{FakeConnector, FakeDavServer, FakeServer, QRESYNC};
use hermod_engine::{
    AccountId, AddressBookId, ConflictChoice, ContactCard, ContactId, DavAccountConfig,
    DavCollectionKind, DavProblem, Engine, EngineSettings, Error, LabeledValue, PasswordSource,
    SuggestionSource,
};
use hermod_protocol::{LOCAL_ACCOUNT, LOCAL_ADDRESS_BOOK};
use std::sync::Arc;
use tempfile::TempDir;

const ROOT: &str = "/remote.php/dav/";

struct Password;

impl PasswordSource for Password {
    fn password(&self, _account: &AccountId) -> Result<String, Error> {
        Ok("secret".to_owned())
    }

    fn rejected(&self, _account: &AccountId, _password: &str) {}
}

fn id(name: &str) -> AccountId {
    AccountId::new(name).expect("account id")
}

fn local() -> AccountId {
    id(LOCAL_ACCOUNT)
}

fn vcard(uid: &str, name: &str, email: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\nEMAIL:{email}\r\nEND:VCARD\r\n"
    )
}

fn contacts_of(user: &str) -> String {
    format!("{ROOT}addressbooks/users/{user}/contacts/")
}

/// An engine, with the DAV account `cloud` (user ada) on `server` if there is one.
struct Setup {
    _directory: TempDir,
    server: Option<FakeDavServer>,
    engine: Engine<FakeConnector>,
}

impl Setup {
    async fn new(with_dav: bool) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let server = if with_dav {
            Some(FakeDavServer::start("ada", "secret").await)
        } else {
            None
        };
        let mail = FakeServer::new(QRESYNC);
        mail.set_dav_passwords(Arc::new(Password));
        let accounts = server
            .iter()
            .map(|server| DavAccountConfig {
                id: id("cloud"),
                url: server.url(),
                username: "ada".to_owned(),
                contacts: true,
                calendars: false,
                insecure_plain_loopback: false,
                invitations_by: hermod_engine::InvitationsBy::default(),
                collections: hermod_engine::DavCollections::default(),
            })
            .collect();
        let engine = Engine::open(
            directory.path(),
            Vec::new(),
            FakeConnector(mail),
            EngineSettings::default(),
        )
        .expect("open engine")
        .with_dav_accounts(accounts)
        .expect("DAV accounts");
        Self {
            _directory: directory,
            server,
            engine,
        }
    }

    fn server(&self) -> &FakeDavServer {
        self.server.as_ref().expect("a DAV server")
    }

    async fn sync(&self) {
        self.engine.sync_dav(&id("cloud")).await.expect("sync");
    }

    async fn replay(&self) {
        self.engine.replay_dav(&id("cloud")).await.expect("replay");
    }

    async fn local_book(&self) -> AddressBookId {
        AddressBookId(self.engine.local_address_book().await.expect("Local").id)
    }

    async fn cloud_book(&self) -> AddressBookId {
        let accounts = self.engine.dav_accounts().await.expect("accounts");
        AddressBookId(accounts[0].address_books[0].id)
    }

    /// The contacts listed here as (address book, name).
    async fn contacts(&self) -> Vec<(i64, String)> {
        let mut found: Vec<(i64, String)> = self
            .engine
            .contact_list()
            .await
            .expect("list")
            .into_iter()
            .map(|entry| (entry.address_book, entry.name.unwrap_or_default()))
            .collect();
        found.sort();
        found
    }

    async fn contact(&self, name: &str) -> ContactId {
        let entries = self.engine.contact_list().await.expect("list");
        entries
            .iter()
            .find(|entry| entry.name.as_deref() == Some(name))
            .map_or_else(
                || panic!("{name} not in {entries:?}"),
                |entry| ContactId(entry.id),
            )
    }

    async fn pending(&self) -> usize {
        self.engine
            .pending_dav_changes()
            .await
            .expect("pending")
            .iter()
            .map(|(_, count)| count)
            .sum()
    }

    /// Ada in Local.
    async fn with_local_ada(&self) -> ContactId {
        let book = self.local_book().await;
        self.engine
            .save_contact(book, None, vcard("ada", "Ada Lovelace", "ada@example.org"))
            .await
            .expect("save in Local")
    }

    /// Whether the server's Contacts holds a contact with this UID.
    fn on_server(&self, uid: &str) -> bool {
        let server = self.server();
        server.hrefs(&contacts_of("ada")).iter().any(|href| {
            server
                .data(href)
                .is_some_and(|data| data.contains(&format!("UID:{uid}")))
        })
    }
}

/// Grace Hopper made in Local, without a DAV account.
async fn grace_in_local(setup: &Setup) -> (AddressBookId, ContactId, ContactCard) {
    let summary = setup.engine.local_address_book().await.expect("Local");
    assert!(summary.local && summary.default && !summary.read_only);
    assert_eq!(
        (summary.account.as_str(), summary.name.as_str()),
        (LOCAL_ACCOUNT, "Local")
    );
    let book = AddressBookId(summary.id);
    let card = ContactCard {
        formatted_name: "Grace Hopper".to_owned(),
        emails: vec![LabeledValue {
            label: None,
            value: "grace@navy.example".to_owned(),
        }],
        ..ContactCard::default()
    };
    let grace = setup
        .engine
        .create_contact(book, &card)
        .await
        .expect("create");
    (book, grace, card)
}

#[tokio::test]
async fn local_contacts_are_kept_without_a_dav_account_and_without_a_queue() {
    let setup = Setup::new(false).await;
    let (book, grace, _) = grace_in_local(&setup).await;
    assert_eq!(
        setup.contacts().await,
        vec![(book.0, "Grace Hopper".to_owned())]
    );
    let stored = setup.engine.contact(grace).await.expect("stored");
    assert!(
        stored.remote_id.starts_with("local:"),
        "{}",
        stored.remote_id
    );
    assert_eq!(setup.pending().await, 0);

    // Autocomplete and the lookup by address find it.
    let suggestions = setup
        .engine
        .recipient_suggestions("grac", 10)
        .await
        .expect("suggestions");
    assert_eq!(suggestions.len(), 1);
    assert_eq!(suggestions[0].email, "grace@navy.example");
    assert_eq!(suggestions[0].source, SuggestionSource::Contact);
    assert_eq!(
        setup
            .engine
            .contact_by_address("Grace@Navy.example")
            .await
            .expect("lookup"),
        Some(grace)
    );
    assert_eq!(
        setup
            .engine
            .contact_by_address("eve@navy.example")
            .await
            .expect("lookup"),
        None
    );
}

#[tokio::test]
async fn local_contacts_are_edited_and_deleted_without_a_queue() {
    let setup = Setup::new(false).await;
    let (_, grace, card) = grace_in_local(&setup).await;
    let stored = setup.engine.contact(grace).await.expect("stored");

    // An edit gives it a new version (the list reloads its photo then).
    let edited = ContactCard {
        formatted_name: "Grace Brewster Hopper".to_owned(),
        ..card
    };
    setup
        .engine
        .update_contact(grace, &edited)
        .await
        .expect("edit");
    let changed = setup.engine.contact(grace).await.expect("stored");
    assert_ne!(changed.version, stored.version);
    assert_eq!(changed.remote_id, stored.remote_id);
    let details = setup.engine.contact_details(grace).await.expect("details");
    assert_eq!(details.card.formatted_name, "Grace Brewster Hopper");
    assert!(!details.pending);
    assert_eq!(details.address_book_name, "Local");

    setup.engine.delete_contact(grace).await.expect("delete");
    assert_eq!(setup.contacts().await, Vec::new());
    assert_eq!(
        setup
            .engine
            .local_address_book()
            .await
            .expect("Local")
            .contact_count,
        0
    );
    assert_eq!(setup.pending().await, 0);
}

async fn defaults(setup: &Setup) -> (bool, bool) {
    let local = setup
        .engine
        .local_address_book()
        .await
        .expect("Local")
        .default;
    let accounts = setup.engine.dav_accounts().await.expect("accounts");
    let cloud = accounts[0].address_books[0].default;
    let listed = accounts[0]
        .collections
        .iter()
        .any(|collection| collection.default);
    assert_eq!(cloud, listed);
    (local, cloud)
}

#[tokio::test]
async fn local_is_the_default_when_chosen_or_when_no_dav_address_book_takes_contacts() {
    let setup = Setup::new(true).await;
    setup.sync().await;
    // A writable DAV address book and no choice: new contacts go to the first writable one.
    assert_eq!(defaults(&setup).await, (false, false));

    let kind = DavCollectionKind::AddressBook;
    let href = contacts_of("ada");
    setup
        .engine
        .set_default_collection(&id("cloud"), kind, Some(&href))
        .await
        .expect("cloud default");
    assert_eq!(defaults(&setup).await, (false, true));
    setup
        .engine
        .set_default_collection(&local(), kind, Some(LOCAL_ADDRESS_BOOK))
        .await
        .expect("Local default");
    assert_eq!(defaults(&setup).await, (true, false));
    assert!(setup.engine.preferences().contacts.local_default);
    assert_eq!(
        setup.engine.config().dav[0]
            .collections
            .default_address_book,
        None
    );
    // Choosing the DAV address book again takes it back from Local.
    setup
        .engine
        .set_default_collection(&id("cloud"), kind, Some(&href))
        .await
        .expect("cloud default");
    assert_eq!(defaults(&setup).await, (false, true));
    assert!(!setup.engine.preferences().contacts.local_default);
    setup
        .engine
        .set_default_collection(&local(), kind, Some(LOCAL_ADDRESS_BOOK))
        .await
        .expect("Local default");
    setup.engine.clear_default(kind).await.expect("no default");
    assert_eq!(defaults(&setup).await, (false, false));
    // Local is no calendar, and no other collection of its account.
    assert!(
        setup
            .engine
            .set_default_collection(
                &local(),
                DavCollectionKind::Calendar,
                Some(LOCAL_ADDRESS_BOOK)
            )
            .await
            .is_err()
    );
    assert!(
        setup
            .engine
            .set_default_collection(&local(), kind, Some("/other/"))
            .await
            .is_err()
    );

    // Only a read-only DAV address book: new contacts go to Local.
    setup.server().set_read_only(&contacts_of("ada"), true);
    setup.sync().await;
    assert_eq!(defaults(&setup).await, (true, false));
}

#[tokio::test]
async fn a_dav_account_added_with_a_default_address_book_takes_it_from_local() {
    let setup = Setup::new(true).await;
    let kind = DavCollectionKind::AddressBook;
    setup
        .engine
        .set_default_collection(&local(), kind, Some(LOCAL_ADDRESS_BOOK))
        .await
        .expect("Local default");
    let mut collections = hermod_engine::DavCollections::default();
    collections.set_default(kind, Some(&contacts_of("bob")));
    let account = DavAccountConfig {
        id: id("other"),
        url: setup.server().url(),
        username: "bob".to_owned(),
        contacts: true,
        calendars: false,
        insecure_plain_loopback: false,
        invitations_by: hermod_engine::InvitationsBy::default(),
        collections,
    };
    setup.engine.add_dav_account(account).await.expect("add");
    assert!(!setup.engine.preferences().contacts.local_default);
}

#[tokio::test]
async fn no_account_can_take_the_local_account_id() {
    let setup = Setup::new(true).await;
    let account = DavAccountConfig {
        id: local(),
        url: setup.server().url(),
        username: "ada".to_owned(),
        contacts: true,
        calendars: false,
        insecure_plain_loopback: false,
        invitations_by: hermod_engine::InvitationsBy::default(),
        collections: hermod_engine::DavCollections::default(),
    };
    assert!(matches!(
        setup.engine.add_dav_account(account).await,
        Err(Error::DuplicateAccount(_))
    ));
}

#[test]
fn the_engine_does_not_open_a_mail_account_with_the_local_id() {
    let directory = TempDir::new().expect("temporary directory");
    let account = hermod_engine::AccountConfig {
        id: local(),
        incoming: hermod_engine::Incoming::Imap(hermod_engine::ImapServer {
            host: "imap.example.invalid".to_owned(),
            port: 993,
            security: hermod_engine::ConnectionSecurity::Tls,
            username: "me".to_owned(),
        }),
        smtp: None,
        sender: None,
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
    };
    let opened = Engine::open(
        directory.path(),
        vec![account],
        FakeConnector(FakeServer::new(QRESYNC)),
        EngineSettings::default(),
    );
    assert!(matches!(opened, Err(Error::InvalidSettings(_))));
}

#[tokio::test]
async fn a_local_contact_moved_to_the_server_stays_hidden_until_the_copy_is_there() {
    let setup = Setup::new(true).await;
    setup.sync().await;
    let ada = setup.with_local_ada().await;
    let target = setup.cloud_book().await;
    setup.server().set_unavailable(true);
    let copy = setup.engine.move_contact(ada, target).await.expect("move");
    // Shown at once in the target only; the Local contact waits, hidden.
    assert_eq!(
        setup.contacts().await,
        vec![(target.0, "Ada Lovelace".to_owned())]
    );
    assert!(setup.engine.contact(ada).await.is_ok());
    assert_eq!(
        setup
            .engine
            .local_address_book()
            .await
            .expect("Local")
            .contact_count,
        0
    );
    assert_eq!(
        setup
            .engine
            .contact_by_address("ada@example.org")
            .await
            .expect("lookup"),
        Some(copy)
    );
    // The search finds the copy only.
    let found = setup
        .engine
        .search_contacts("ada", 10)
        .await
        .expect("search");
    assert_eq!(found.len(), 1, "{found:?}");
    // Moving it again is refused: it is moving already.
    assert!(setup.engine.move_contact(ada, target).await.is_err());
    assert!(setup.engine.replay_dav(&id("cloud")).await.is_err());
    assert!(setup.engine.contact(ada).await.is_ok());

    setup.server().set_unavailable(false);
    setup.replay().await;
    assert!(setup.on_server("ada"));
    assert!(
        setup.engine.contact(ada).await.is_err(),
        "the Local contact is gone"
    );
    assert_eq!(setup.pending().await, 0);
    setup.sync().await;
    assert_eq!(
        setup.contacts().await,
        vec![(target.0, "Ada Lovelace".to_owned())]
    );
}

#[tokio::test]
async fn a_local_contact_whose_copy_the_server_refuses_comes_back() {
    let setup = Setup::new(true).await;
    // Another contact with the same UID in the target: the server refuses the copy.
    setup.server().put(
        &contacts_of("ada"),
        "ada.vcf",
        &vcard("ada", "Ada Other", "other@example.org"),
    );
    setup.sync().await;
    let ada = setup.with_local_ada().await;
    let local_book = setup.local_book().await;
    let target = setup.cloud_book().await;
    setup.engine.move_contact(ada, target).await.expect("move");
    setup.replay().await;
    let conflicts = setup.engine.dav_conflicts().await.expect("conflicts");
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert!(matches!(conflicts[0].problem, DavProblem::Refused(_)));
    // Hidden while the user decides.
    assert!(
        !setup
            .contacts()
            .await
            .contains(&(local_book.0, "Ada Lovelace".to_owned()))
    );

    setup
        .engine
        .resolve_dav_conflict(conflicts[0].id, ConflictChoice::TakeTheirs)
        .await
        .expect("take theirs");
    setup.sync().await;
    let mut expected = vec![
        (target.0, "Ada Other".to_owned()),
        (local_book.0, "Ada Lovelace".to_owned()),
    ];
    expected.sort();
    assert_eq!(setup.contacts().await, expected);
    assert_eq!(setup.pending().await, 0);
}

#[tokio::test]
async fn a_copy_moved_back_to_local_before_it_was_saved_is_the_local_contact_again() {
    let setup = Setup::new(true).await;
    setup.sync().await;
    let ada = setup.with_local_ada().await;
    let local_book = setup.local_book().await;
    let target = setup.cloud_book().await;
    setup.server().set_unavailable(true);
    let copy = setup.engine.move_contact(ada, target).await.expect("move");
    let back = setup
        .engine
        .move_contact(copy, local_book)
        .await
        .expect("move back");
    assert_eq!(back, ada);
    assert_eq!(
        setup.contacts().await,
        vec![(local_book.0, "Ada Lovelace".to_owned())]
    );
    assert_eq!(setup.pending().await, 0);
    setup.server().set_unavailable(false);
    setup.replay().await;
    assert!(!setup.on_server("ada"));
}

#[tokio::test]
async fn deleting_the_copy_before_it_was_saved_deletes_the_local_contact() {
    let setup = Setup::new(true).await;
    setup.sync().await;
    let ada = setup.with_local_ada().await;
    let target = setup.cloud_book().await;
    setup.server().set_unavailable(true);
    let copy = setup.engine.move_contact(ada, target).await.expect("move");
    setup
        .engine
        .delete_contact(copy)
        .await
        .expect("delete the copy");
    assert_eq!(setup.contacts().await, Vec::new());
    assert!(setup.engine.contact(ada).await.is_err());
    assert_eq!(setup.pending().await, 0);
}

#[tokio::test]
async fn a_contact_moved_to_local_is_made_there_at_once_and_deleted_on_the_server_later() {
    let setup = Setup::new(true).await;
    let original = setup.server().put(
        &contacts_of("ada"),
        "eve.vcf",
        &vcard("eve", "Eve", "eve@example.org"),
    );
    setup.sync().await;
    let local_book = setup.local_book().await;
    setup.server().set_unavailable(true);
    let copy = setup
        .engine
        .move_contact(setup.contact("Eve").await, local_book)
        .await
        .expect("move offline");
    assert_eq!(
        setup.contacts().await,
        vec![(local_book.0, "Eve".to_owned())]
    );
    assert!(
        setup
            .engine
            .contact(copy)
            .await
            .expect("copy")
            .vcard
            .contains("UID:eve")
    );
    assert_eq!(setup.pending().await, 1);
    assert!(setup.server().data(&original).is_some());

    setup.server().set_unavailable(false);
    setup.replay().await;
    assert_eq!(setup.server().data(&original), None);
    assert_eq!(setup.pending().await, 0);
    setup.sync().await;
    assert_eq!(
        setup.contacts().await,
        vec![(local_book.0, "Eve".to_owned())]
    );
}

#[tokio::test]
async fn a_contact_moved_to_local_and_changed_on_the_server_stays_in_local_too() {
    let setup = Setup::new(true).await;
    setup.server().put(
        &contacts_of("ada"),
        "eve.vcf",
        &vcard("eve", "Eve", "eve@example.org"),
    );
    setup.sync().await;
    let local_book = setup.local_book().await;
    setup.server().set_unavailable(true);
    setup
        .engine
        .move_contact(setup.contact("Eve").await, local_book)
        .await
        .expect("move offline");
    setup.server().set_unavailable(false);
    setup.server().put(
        &contacts_of("ada"),
        "eve.vcf",
        &vcard("eve", "Eve", "eve@work.example.org"),
    );
    setup.replay().await;
    let conflicts = setup.engine.dav_conflicts().await.expect("conflicts");
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert!(conflicts[0].deletion && conflicts[0].moved_to_local);
    setup
        .engine
        .resolve_dav_conflict(conflicts[0].id, ConflictChoice::TakeTheirs)
        .await
        .expect("take theirs");
    setup.sync().await;
    let books: Vec<i64> = setup
        .contacts()
        .await
        .iter()
        .map(|(book, _)| *book)
        .collect();
    assert_eq!(books.len(), 2);
    assert!(books.contains(&local_book.0));
}

#[tokio::test]
async fn a_new_contact_not_yet_on_the_server_moves_to_local_without_a_queue() {
    let setup = Setup::new(true).await;
    setup.sync().await;
    let cloud = setup.cloud_book().await;
    let local_book = setup.local_book().await;
    setup.server().set_unavailable(true);
    let eve = setup
        .engine
        .save_contact(cloud, None, vcard("eve", "Eve", "eve@example.org"))
        .await
        .expect("new offline");
    setup
        .engine
        .move_contact(eve, local_book)
        .await
        .expect("move");
    assert_eq!(
        setup.contacts().await,
        vec![(local_book.0, "Eve".to_owned())]
    );
    assert_eq!(setup.pending().await, 0);
    setup.server().set_unavailable(false);
    setup.replay().await;
    assert!(!setup.on_server("eve"));
}
