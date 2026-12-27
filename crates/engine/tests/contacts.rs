//! The contacts of DAV accounts against the in-process fake DAV server through the real CardDAV
//! backend: initial and incremental sync, deletions, an invalidated sync token, a server
//! without `sync-collection`, unreadable vCards, changes queued and guarded by the version
//! (offline, conflicts and the user's choice, a read-only address book), the editor's fields,
//! a refused password, and the recipient suggestions of the compose window.

use hermod_engine::fake::{FakeConnector, FakeDavServer, FakeServer, QRESYNC};
use hermod_engine::{
    AccountConfig, AccountId, AddressBookId, BackendError, ConflictChoice, ConnectionSecurity,
    ContactCard, ContactId, DavAccountConfig, DavConflict, DavProblem, Engine, EngineEvent,
    EngineSettings, Error, ImapServer, Incoming, ItemCounts, LabeledValue, PasswordSource,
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
            invitations_by: hermod_engine::InvitationsBy::default(),
            collections: hermod_engine::DavCollections::default(),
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

    /// Replays the waiting changes (the server must be up).
    async fn replay(&self) {
        self.engine.replay_dav(&cloud()).await.expect("replay");
    }

    /// Puts `card` over the item at `href` (someone else's change).
    fn put_over(&self, href: &str, card: &str) {
        self.dav.put(
            &self.book,
            href.rsplit('/').next().expect("file name"),
            card,
        );
    }

    async fn conflicts(&self) -> Vec<DavConflict> {
        self.engine.dav_conflicts().await.expect("conflicts")
    }

    async fn single_conflict(&self) -> DavConflict {
        let mut conflicts = self.conflicts().await;
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        conflicts.remove(0)
    }

    async fn contact_named(&self, name: &str) -> ContactId {
        let entries = self.engine.contact_list().await.expect("list");
        let entry = entries
            .iter()
            .find(|entry| entry.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("{name} not in {entries:?}"));
        ContactId(entry.id)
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
        invitation_calendar: None,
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
async fn an_edit_in_an_address_book_deleted_on_the_server_waits_for_the_users_choice() {
    let setup = Setup::new().await;
    let work = setup.dav.add_address_book("work", "Work");
    setup.dav.put(
        &work,
        "ann.vcf",
        &vcard("ann", "Ann", "ann@work.example.invalid"),
    );
    setup.sync().await;
    let ann = setup.contact_named("Ann").await;
    let mut card = setup
        .engine
        .contact_details(ann)
        .await
        .expect("details")
        .card;
    card.emails[0].value = "ann@new.example.invalid".to_owned();
    setup
        .engine
        .update_contact(ann, &card)
        .await
        .expect("saved here");
    setup.dav.remove_collection(&work);
    setup.replay().await;
    setup.sync().await;
    // The edit is neither lost silently nor stuck: the user sees it and settles it.
    assert_eq!(setup.emails("ann").await, vec!["ann@new.example.invalid"]);
    let conflict = setup.single_conflict().await;
    // A PUT into a missing collection: 409 Conflict (RFC 4918, 9.7.1).
    assert!(
        matches!(conflict.problem, DavProblem::Refused(_)),
        "{conflict:?}"
    );
    setup
        .engine
        .resolve_dav_conflict(conflict.id, ConflictChoice::TakeTheirs)
        .await
        .expect("take theirs");
    setup.sync().await;
    assert_eq!(setup.emails("ann").await, Vec::<String>::new());
    assert_eq!(setup.conflicts().await, Vec::new());
    let accounts = setup.engine.dav_accounts().await.expect("accounts");
    assert_eq!(accounts[0].address_books.len(), 1, "{accounts:?}");
}

#[tokio::test]
async fn contacts_are_switched_off_only_once_a_waiting_change_is_settled() {
    let setup = Setup::new().await;
    let href = setup.put("ann.vcf", &vcard("ann", "Ann", "ann@work.example.invalid"));
    setup.sync().await;
    let ann = setup.contact_named("Ann").await;
    setup.put_over(
        &href,
        &vcard("ann", "Ann (theirs)", "ann@work.example.invalid"),
    );
    let mut card = setup
        .engine
        .contact_details(ann)
        .await
        .expect("details")
        .card;
    card.note = "mine".to_owned();
    setup
        .engine
        .update_contact(ann, &card)
        .await
        .expect("saved here");
    setup.replay().await;
    let conflict = setup.single_conflict().await;
    // Contacts switched off: refused while the change waits, the contact stays.
    let account = DavAccountConfig {
        id: cloud(),
        url: setup.dav.url(),
        username: "ada".to_owned(),
        contacts: false,
        calendars: false,
        insecure_plain_loopback: false,
        invitations_by: hermod_engine::InvitationsBy::default(),
        collections: hermod_engine::DavCollections::default(),
    };
    let refused = setup.engine.update_dav_account(account.clone()).await;
    assert!(
        matches!(refused, Err(Error::CollectionHasChanges { .. })),
        "{refused:?}"
    );
    assert_eq!(setup.contact_named("Ann").await, ann);
    setup
        .engine
        .resolve_dav_conflict(conflict.id, ConflictChoice::TakeTheirs)
        .await
        .expect("settled");
    assert_eq!(setup.conflicts().await, Vec::new());
    setup
        .engine
        .update_dav_account(account)
        .await
        .expect("switched off");
    assert_eq!(setup.engine.contact_list().await.expect("list").len(), 0);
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
async fn saving_and_deleting_contacts_is_queued_and_guarded_by_the_stored_version() {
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
    // Here at once, on the server after the replay.
    assert_eq!(setup.emails("eve").await, vec!["eve@example.invalid"]);
    setup.replay().await;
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

    // Someone else changes it: the change waits for the user instead of overwriting theirs.
    setup.put_over(
        &href,
        &vcard("urn:uuid:eve", "Eve (theirs)", "eve@example.invalid"),
    );
    let mine = vcard("urn:uuid:eve", "Eve (mine)", "eve@mine.example.invalid");
    setup
        .engine
        .save_contact(book, Some(created), mine)
        .await
        .expect("saved here");
    setup.replay().await;
    assert!(
        setup
            .dav
            .data(&href)
            .expect("kept")
            .contains("Eve (theirs)")
    );
    let conflict = setup.single_conflict().await;
    assert_eq!(conflict.problem, DavProblem::ChangedThere);
    assert_eq!(conflict.title, "Eve (mine)");
    assert_eq!(conflict.item, Some(created.0));
    // A sync leaves the waiting change alone.
    setup.sync().await;
    assert_eq!(setup.emails("eve").await, vec!["eve@mine.example.invalid"]);

    // Keep mine: saved over their version.
    setup
        .engine
        .resolve_dav_conflict(conflict.id, ConflictChoice::KeepMine)
        .await
        .expect("keep mine");
    setup.replay().await;
    assert!(setup.dav.data(&href).expect("kept").contains("Eve (mine)"));
    assert_eq!(setup.conflicts().await, Vec::new());
}

#[tokio::test]
async fn a_deletion_of_a_contact_changed_on_the_server_waits_for_the_users_choice() {
    let setup = Setup::new().await;
    let href = setup.put(
        "eve.vcf",
        &vcard("urn:uuid:eve", "Eve", "eve@example.invalid"),
    );
    setup.sync().await;
    let created = setup.contact_named("Eve").await;

    // They change it and the user deletes it: take theirs brings it back.
    setup.put_over(
        &href,
        &vcard("urn:uuid:eve", "Eve (theirs again)", "eve@example.invalid"),
    );
    setup.engine.delete_contact(created).await.expect("delete");
    assert_eq!(setup.emails("eve").await, Vec::<String>::new());
    setup.replay().await;
    let conflict = setup.single_conflict().await;
    assert!(conflict.deletion);
    assert_eq!(conflict.item, None);
    setup
        .engine
        .resolve_dav_conflict(conflict.id, ConflictChoice::TakeTheirs)
        .await
        .expect("take theirs");
    assert_eq!(setup.emails("eve").await, vec!["eve@example.invalid"]);
    assert!(setup.dav.data(&href).is_some());

    // A deletion based on the current version goes through.
    let restored = setup.contact_named("Eve (theirs again)").await;
    setup.engine.delete_contact(restored).await.expect("delete");
    setup.replay().await;
    assert_eq!(setup.dav.data(&href), None);
    assert_eq!(setup.conflicts().await, Vec::new());
}

#[tokio::test]
async fn the_editor_changes_its_fields_and_keeps_the_rest_of_the_vcard() {
    let setup = Setup::new().await;
    let href = setup.put(
        "grace.vcf",
        "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:urn:uuid:grace\r\nFN:Grace Hopper\r\n\
         N:Hopper;Grace;Brewster;Rear Admiral;\r\nEMAIL;TYPE=work:grace@navy.example.invalid\r\n\
         TEL;TYPE=cell:+1 555 0100\r\nX-SOCIALPROFILE;TYPE=mastodon:https://social.example.invalid/@grace\r\n\
         CATEGORIES:Navy,Computing\r\nEND:VCARD\r\n",
    );
    setup.sync().await;
    let contact = setup.contact_named("Grace Hopper").await;
    let details = setup
        .engine
        .contact_details(contact)
        .await
        .expect("details");
    assert!(!details.read_only);
    assert_eq!(details.card.given_name, "Grace");
    assert_eq!(details.card.emails[0].label.as_deref(), Some("work"));
    let mut card = details.card;
    card.emails.push(LabeledValue {
        label: Some("home".to_owned()),
        value: "grace@home.example.invalid".to_owned(),
    });
    card.organization = "US Navy".to_owned();
    card.birthday = Some("1906-12-09".to_owned());
    setup
        .engine
        .update_contact(contact, &card)
        .await
        .expect("update");
    setup.replay().await;
    let saved = setup.dav.data(&href).expect("on the server");
    for kept in [
        "X-SOCIALPROFILE;TYPE=mastodon:https://social.example.invalid/@grace",
        "CATEGORIES:Navy,Computing",
        "N:Hopper;Grace;Brewster;Rear Admiral;",
        "TEL;TYPE=cell:+1 555 0100",
        "grace@navy.example.invalid",
        "grace@home.example.invalid",
        "ORG:US Navy",
        "BDAY:19061209",
    ] {
        assert!(saved.contains(kept), "{kept} missing:\n{saved}");
    }
    let again = setup
        .engine
        .contact_details(contact)
        .await
        .expect("details");
    assert_eq!(again.card, card);
    assert!(!again.pending);
}

#[tokio::test]
async fn keep_mine_keeps_their_changes_to_fields_i_did_not_edit() {
    let setup = Setup::new().await;
    let href = setup.put(
        "eve.vcf",
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:urn:uuid:eve\r\nFN:Eve\r\n\
         EMAIL:eve@example.invalid\r\nNOTE:Old note\r\nEND:VCARD\r\n",
    );
    setup.sync().await;
    let contact = setup.contact_named("Eve").await;
    let mut card = setup
        .engine
        .contact_details(contact)
        .await
        .expect("details")
        .card;
    card.emails[0].value = "eve@mine.example.invalid".to_owned();
    setup
        .engine
        .update_contact(contact, &card)
        .await
        .expect("saved here");
    // Meanwhile they change the note and add a phone number.
    setup.put_over(
        &href,
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:urn:uuid:eve\r\nFN:Eve\r\n\
         EMAIL:eve@example.invalid\r\nNOTE:Their note\r\nTEL:+1 555 0100\r\n\
         X-THEIRS:kept\r\nEND:VCARD\r\n",
    );
    setup.replay().await;
    let conflict = setup.single_conflict().await;
    assert_eq!(conflict.problem, DavProblem::ChangedThere);
    setup
        .engine
        .resolve_dav_conflict(conflict.id, ConflictChoice::KeepMine)
        .await
        .expect("keep mine");
    setup.replay().await;
    let saved = setup.dav.data(&href).expect("on the server");
    for expected in [
        "eve@mine.example.invalid",
        "NOTE:Their note",
        "TEL:+1 555 0100",
        "X-THEIRS:kept",
    ] {
        assert!(saved.contains(expected), "{expected} missing:\n{saved}");
    }
    assert!(!saved.contains("eve@example.invalid"), "{saved}");
    assert_eq!(setup.conflicts().await, Vec::new());
}

#[tokio::test]
async fn keep_mine_keeps_the_emails_they_added_next_to_mine() {
    let setup = Setup::new().await;
    let href = setup.put(
        "eve.vcf",
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:urn:uuid:eve\r\nFN:Eve\r\n\
         EMAIL:eve@example.invalid\r\nEND:VCARD\r\n",
    );
    setup.sync().await;
    let contact = setup.contact_named("Eve").await;
    let mut card = setup
        .engine
        .contact_details(contact)
        .await
        .expect("details")
        .card;
    card.emails.push(LabeledValue {
        label: None,
        value: "eve@mine.example.invalid".to_owned(),
    });
    setup
        .engine
        .update_contact(contact, &card)
        .await
        .expect("saved here");
    setup.put_over(
        &href,
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:urn:uuid:eve\r\nFN:Eve\r\n\
         EMAIL:eve@example.invalid\r\nEMAIL:eve@theirs.example.invalid\r\nEND:VCARD\r\n",
    );
    setup.replay().await;
    let conflict = setup.single_conflict().await;
    assert!(conflict.keeps_their_changes);
    setup
        .engine
        .resolve_dav_conflict(conflict.id, ConflictChoice::KeepMine)
        .await
        .expect("keep mine");
    setup.replay().await;
    let saved = setup.dav.data(&href).expect("on the server");
    for expected in [
        "eve@example.invalid",
        "eve@mine.example.invalid",
        "eve@theirs.example.invalid",
    ] {
        assert!(saved.contains(expected), "{expected} missing:\n{saved}");
    }
}

#[tokio::test]
async fn a_contact_made_in_the_editor_is_created_and_found() {
    let setup = Setup::new().await;
    setup.sync().await;
    let created = setup
        .engine
        .create_contact(
            setup.book_id().await,
            &ContactCard {
                formatted_name: "Ada Lovelace".to_owned(),
                emails: vec![LabeledValue {
                    label: None,
                    value: "ada@example.invalid".to_owned(),
                }],
                ..ContactCard::default()
            },
        )
        .await
        .expect("create");
    setup.replay().await;
    let stored = setup.engine.contact(created).await.expect("stored");
    let text = setup.dav.data(&stored.remote_id).expect("on the server");
    assert!(
        text.contains("FN:Ada Lovelace") && text.contains("UID:"),
        "{text}"
    );
    let listed = setup.engine.find_contacts("lov").await.expect("search");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, created.0);
}

#[tokio::test]
async fn a_change_made_offline_is_saved_when_the_server_is_back() {
    let setup = Setup::new().await;
    setup.sync().await;
    let book = setup.book_id().await;
    setup.dav.set_unavailable(true);
    let created = setup
        .engine
        .save_contact(
            book,
            None,
            vcard("urn:uuid:offline", "Olivia", "olivia@example.invalid"),
        )
        .await
        .expect("saved here while offline");
    assert!(setup.engine.replay_dav(&cloud()).await.is_err());
    assert_eq!(setup.emails("olivia").await, vec!["olivia@example.invalid"]);
    assert!(
        setup
            .engine
            .contact_details(created)
            .await
            .expect("details")
            .pending
    );
    assert_eq!(setup.conflicts().await, Vec::new());

    setup.dav.set_unavailable(false);
    setup.replay().await;
    let stored = setup.engine.contact(created).await.expect("stored");
    assert!(
        setup
            .dav
            .data(&stored.remote_id)
            .expect("on the server")
            .contains("Olivia")
    );
    assert!(
        !setup
            .engine
            .contact_details(created)
            .await
            .expect("details")
            .pending
    );
    assert_eq!(
        setup.engine.pending_dav_changes().await.expect("pending"),
        Vec::new()
    );
}

/// The sync has already asked for the server's newer Ann when the user saves an edit of her:
/// the edit is kept, and the user chooses.
#[tokio::test]
async fn an_edit_made_while_a_sync_fetches_the_contact_is_not_overwritten() {
    let setup = Setup::new().await;
    let href = setup.put("ann.vcf", &vcard("ann", "Ann", "ann@example.invalid"));
    setup.sync().await;
    let (book, ann) = (setup.book_id().await, setup.contact_named("Ann").await);
    setup.put_over(&href, &vcard("ann", "Ann (theirs)", "ann@example.invalid"));
    setup
        .dav
        .set_fetch_delay(std::time::Duration::from_millis(300));
    let before = setup.dav.requests().len();
    let edit = async {
        while !setup.dav.requests()[before..]
            .iter()
            .any(|request| request.ends_with("addressbook-multiget"))
        {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let mine = vcard("ann", "Ann (mine)", "ann@mine.example.invalid");
        setup.engine.save_contact(book, Some(ann), mine).await
    };
    let account = cloud();
    let (synced, saved) = tokio::join!(setup.engine.sync_dav(&account), edit);
    synced.expect("sync");
    saved.expect("saved here");
    setup.replay().await;

    assert_eq!(setup.emails("ann").await, vec!["ann@mine.example.invalid"]);
    assert_eq!(
        setup.single_conflict().await.problem,
        DavProblem::ChangedThere
    );
    let there = setup.dav.data(&href).expect("kept");
    assert!(there.contains("Ann (theirs)"), "{there}");
}

/// Ann on the server and here, with an edit the server answers with `status`; returns her
/// href too.
async fn with_a_failing_edit_of_ann(status: http::StatusCode) -> (Setup, String) {
    let setup = Setup::new().await;
    let href = setup.put("ann.vcf", &vcard("ann", "Ann", "ann@example.invalid"));
    setup.sync().await;
    setup.dav.fail_changes(&href, status);
    setup
        .engine
        .save_contact(
            setup.book_id().await,
            Some(setup.contact_named("Ann").await),
            vcard("ann", "Ann (mine)", "ann@mine.example.invalid"),
        )
        .await
        .expect("saved here");
    (setup, href)
}

#[tokio::test]
async fn a_change_the_server_fails_on_holds_back_neither_the_others_nor_the_sync() {
    let (setup, href) = with_a_failing_edit_of_ann(http::StatusCode::INTERNAL_SERVER_ERROR).await;
    let book = setup.book_id().await;
    let bob = setup
        .engine
        .save_contact(book, None, vcard("bob", "Bob", "bob@example.invalid"))
        .await
        .expect("saved here");
    setup.put("eve.vcf", &vcard("eve", "Eve", "eve@example.invalid"));

    let error = setup.engine.sync_dav(&cloud()).await.unwrap_err();
    assert!(error.to_string().contains("Ann (mine)"), "{error}");
    let bob = setup.engine.contact(bob).await.expect("bob").remote_id;
    assert!(setup.dav.data(&bob).is_some(), "Bob is on the server");
    assert_eq!(setup.emails("eve").await, vec!["eve@example.invalid"]);
    // Ann's change is not lost to the sync, and nothing for the user to settle.
    assert_eq!(setup.emails("ann").await, vec!["ann@mine.example.invalid"]);
    assert_eq!(setup.conflicts().await, Vec::new());
    assert_eq!(
        setup.engine.pending_dav_changes().await.expect("pending"),
        vec![(cloud(), 1)]
    );

    setup.dav.accept_changes(&href);
    setup.sync().await;
    assert!(
        setup
            .dav
            .data(&href)
            .expect("ann")
            .contains("FN:Ann (mine)")
    );
}

#[tokio::test]
async fn a_change_made_although_the_server_reported_a_failure_counts_as_saved() {
    let setup = Setup::new().await;
    setup.sync().await;
    let href = format!("{}bob.vcf", setup.book);
    setup
        .dav
        .fail_after_changes(&href, http::StatusCode::BAD_GATEWAY);
    setup
        .engine
        .save_contact(
            setup.book_id().await,
            None,
            vcard("bob", "Bob", "bob@example.invalid"),
        )
        .await
        .expect("saved here");
    // Whichever replay came first, the next one finds the contact there.
    let _ = setup.engine.sync_dav(&cloud()).await;
    setup.sync().await;
    assert_eq!(setup.emails("bob").await, vec!["bob@example.invalid"]);
    assert_eq!(setup.dav.hrefs(&setup.book), vec![href]);
    assert_eq!(setup.conflicts().await, Vec::new());
    assert_eq!(
        setup.engine.pending_dav_changes().await.expect("pending"),
        Vec::new()
    );
}

#[tokio::test]
async fn a_change_without_space_on_the_server_waits_for_the_users_choice() {
    let (setup, href) = with_a_failing_edit_of_ann(http::StatusCode::INSUFFICIENT_STORAGE).await;
    setup.replay().await;
    let conflict = setup.single_conflict().await;
    assert!(
        matches!(&conflict.problem, DavProblem::Refused(reason) if reason.contains("no space")),
        "{conflict:?}"
    );
    setup
        .engine
        .resolve_dav_conflict(conflict.id, ConflictChoice::TakeTheirs)
        .await
        .expect("discarded");
    setup.dav.accept_changes(&href);
    setup.sync().await;
    assert_eq!(setup.emails("ann").await, vec!["ann@example.invalid"]);
}

#[tokio::test]
async fn a_read_only_address_book_refuses_changes() {
    let setup = Setup::new().await;
    setup.put(
        "ada.vcf",
        &vcard("urn:uuid:ada", "Ada", "ada@example.invalid"),
    );
    setup.dav.set_read_only(&setup.book, true);
    setup.sync().await;
    let book = setup.book_id().await;
    let contact = setup.contact_named("Ada").await;
    assert!(
        setup
            .engine
            .contact_details(contact)
            .await
            .expect("details")
            .read_only
    );
    let refused = setup
        .engine
        .save_contact(
            book,
            None,
            vcard("urn:uuid:new", "New", "new@example.invalid"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&refused, Error::DavChange(reason) if reason.contains("read-only")),
        "{refused}"
    );
    assert!(matches!(
        setup.engine.delete_contact(contact).await,
        Err(Error::DavChange(_))
    ));
    assert_eq!(setup.emails("ada").await, vec!["ada@example.invalid"]);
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
        invitations_by: hermod_engine::InvitationsBy::default(),
        collections: hermod_engine::DavCollections::default(),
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

#[tokio::test]
async fn the_list_marks_photos_and_only_an_inline_image_is_handed_out() {
    let setup = Setup::new().await;
    let work = setup.dav.add_address_book("work", "Work");
    let card = |uid: &str, name: &str, photo: &str| {
        format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\n{photo}\r\nEND:VCARD\r\n")
    };
    setup.dav.put(
        &work,
        "ann.vcf",
        &card("ann", "Ann", "PHOTO;ENCODING=b;TYPE=PNG:iVBORw0KGgo="),
    );
    setup.dav.put(
        &work,
        "bob.vcf",
        &card(
            "bob",
            "Bob",
            "PHOTO;VALUE=uri:https://tracker.example.invalid/b.png",
        ),
    );
    setup.dav.put(
        &work,
        "cy.vcf",
        &vcard("cy", "Cy", "cy@work.example.invalid"),
    );
    setup.sync().await;
    let entries = setup.engine.contact_list().await.expect("list");
    let marked = |name: &str| {
        entries
            .iter()
            .find(|entry| entry.name.as_deref() == Some(name))
            .map(|entry| entry.has_photo)
    };
    assert_eq!(marked("Ann"), Some(true));
    assert_eq!(marked("Bob"), Some(false));
    assert_eq!(marked("Cy"), Some(false));
    let ann = setup
        .engine
        .contact_photo(setup.contact_named("Ann").await)
        .await;
    assert_eq!(
        ann.expect("photo").as_deref(),
        Some("data:image/png;base64,iVBORw0KGgo=")
    );
    // A linked photo is never fetched, and a contact without one has none.
    let bob = setup
        .engine
        .contact_photo(setup.contact_named("Bob").await)
        .await;
    assert_eq!(bob.expect("photo"), None);
    let cy = setup
        .engine
        .contact_photo(setup.contact_named("Cy").await)
        .await;
    assert_eq!(cy.expect("photo"), None);
}

#[tokio::test]
async fn a_photo_is_in_the_list_up_to_256_kib_of_image() {
    use base64::Engine as _;
    let setup = Setup::new().await;
    let work = setup.dav.add_address_book("work", "Work");
    for (uid, size) in [("at", 256 * 1024), ("over", 256 * 1024 + 1)] {
        let mut image = b"\x89PNG\r\n\x1a\n".to_vec();
        image.resize(size, 0);
        let photo = base64::engine::general_purpose::STANDARD.encode(image);
        setup.dav.put(
            &work,
            &format!("{uid}.vcf"),
            &format!(
                "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{uid}\r\n\
                 PHOTO;ENCODING=b;TYPE=PNG:{photo}\r\nEND:VCARD\r\n"
            ),
        );
    }
    setup.sync().await;
    let at = setup
        .engine
        .contact_photo(setup.contact_named("at").await)
        .await;
    assert!(at.expect("photo").is_some());
    let over = setup
        .engine
        .contact_photo(setup.contact_named("over").await)
        .await;
    assert_eq!(over.expect("photo"), None);
}

#[tokio::test]
async fn a_photo_that_is_no_raster_image_is_neither_marked_nor_handed_out() {
    let setup = Setup::new().await;
    let work = setup.dav.add_address_book("work", "Work");
    let svg = "PHNjcmlwdD5hbGVydCgxKTwvc2NyaXB0Pg==";
    for (uid, line) in [
        ("mislabelled", format!("PHOTO;ENCODING=b;TYPE=PNG:{svg}")),
        ("svg", format!("PHOTO:data:image/svg+xml;base64,{svg}")),
        (
            "upper",
            "PHOTO:data:IMAGE/PNG;base64,iVBORw0KGgo=".to_owned(),
        ),
    ] {
        setup.dav.put(
            &work,
            &format!("{uid}.vcf"),
            &format!(
                "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{uid}\r\n{line}\r\nEND:VCARD\r\n"
            ),
        );
    }
    setup.sync().await;
    let entries = setup.engine.contact_list().await.expect("list");
    for (name, shown) in [("mislabelled", false), ("svg", false), ("upper", true)] {
        let entry = entries
            .iter()
            .find(|entry| entry.name.as_deref() == Some(name));
        assert_eq!(entry.map(|entry| entry.has_photo), Some(shown), "{name}");
        let photo = setup
            .engine
            .contact_photo(setup.contact_named(name).await)
            .await;
        let expected = shown.then(|| "data:image/png;base64,iVBORw0KGgo=".to_owned());
        assert_eq!(photo.expect("photo"), expected, "{name}");
    }
}

#[tokio::test]
async fn a_redirect_to_another_host_is_reported_for_the_user_to_confirm() {
    let setup = Setup::new().await;
    setup.dav.set_dav_tree(false);
    setup
        .dav
        .set_well_known_redirect("https://dav.other.example/remote.php/dav/");
    let mut events = setup.engine.subscribe();
    let error = setup.engine.sync_dav(&cloud()).await.unwrap_err();
    assert!(
        matches!(&error, Error::Backend(BackendError::Redirected { to, .. })
            if to == "https://dav.other.example/remote.php/dav/"),
        "{error}"
    );
    let mut redirected = None;
    let mut failed = false;
    while let Ok(event) = events.try_recv() {
        match event {
            EngineEvent::DavRedirected { account, from, to } => {
                redirected = Some((account, from, to));
            }
            EngineEvent::DavSyncFailed { .. } => failed = true,
            _ => {}
        }
    }
    let (account, from, to) = redirected.expect("the redirect is reported");
    assert_eq!(account, "cloud");
    assert_eq!(from, "127.0.0.1");
    assert_eq!(to, "https://dav.other.example/remote.php/dav/");
    assert!(!failed, "a redirect to confirm is no plain failure");
}

const MOVED: &str = "https://dav.other.example/remote.php/dav/";

/// Syncs until the discovery is redirected to [`MOVED`].
async fn redirected(setup: &Setup) {
    setup.dav.set_dav_tree(false);
    setup.dav.set_well_known_redirect(MOVED);
    setup.engine.sync_dav(&cloud()).await.expect_err("fails");
    assert_eq!(
        setup.engine.pending_dav_redirect(&cloud()).as_deref(),
        Some(MOVED)
    );
}

#[tokio::test]
async fn an_address_that_was_never_reported_cannot_be_confirmed() {
    let setup = Setup::new().await;
    let before = setup.engine.config().dav_account(&cloud()).cloned();
    let error = setup
        .engine
        .confirm_dav_redirect(&cloud(), (MOVED, &setup.dav.url()))
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Backend(BackendError::Configuration(_))),
        "{error}"
    );
    assert_eq!(setup.engine.config().dav_account(&cloud()).cloned(), before);
    // A sync that fails for another reason reports no address either.
    setup.dav.set_unavailable(true);
    setup.engine.sync_dav(&cloud()).await.expect_err("fails");
    assert_eq!(setup.engine.pending_dav_redirect(&cloud()), None);
    setup
        .engine
        .confirm_dav_redirect(&cloud(), (MOVED, &setup.dav.url()))
        .await
        .expect_err("nothing waits");
}

#[tokio::test]
async fn only_the_address_the_user_was_shown_can_be_confirmed() {
    let setup = Setup::new().await;
    redirected(&setup).await;
    let before = setup.engine.config().dav_account(&cloud()).cloned();
    // The server sends discovery somewhere else while the first address is on screen.
    let other = "https://dav.another.example/remote.php/dav/";
    setup.dav.set_well_known_redirect(other);
    setup.engine.sync_dav(&cloud()).await.expect_err("fails");
    let error = setup
        .engine
        .confirm_dav_redirect(&cloud(), (MOVED, &setup.dav.url()))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("address changed"), "{error}");
    assert_eq!(setup.engine.config().dav_account(&cloud()).cloned(), before);
    // The new address is still waiting, and confirms when it is the one asked about.
    setup
        .engine
        .confirm_dav_redirect(&cloud(), (other, &setup.dav.url()))
        .await
        .expect("confirmed");
    assert_eq!(
        setup
            .engine
            .config()
            .dav_account(&cloud())
            .expect("account")
            .url,
        other
    );
}

#[tokio::test]
async fn a_confirmed_redirect_becomes_the_url_and_keeps_what_is_stored() {
    let setup = Setup::new().await;
    setup.put("ann.vcf", &vcard("ann", "Ann", "ann@example.invalid"));
    setup.sync().await;
    assert_eq!(setup.emails("ann").await, vec!["ann@example.invalid"]);

    redirected(&setup).await;
    setup
        .engine
        .confirm_dav_redirect(&cloud(), (&format!(" {MOVED} "), &setup.dav.url()))
        .await
        .expect("confirmed");
    let stored = setup
        .engine
        .config()
        .dav_account(&cloud())
        .cloned()
        .expect("account");
    assert_eq!(stored.url, MOVED);
    assert_eq!(stored.username, "ada");
    // The contacts stay (another server would have dropped them), and the address is used
    // up: it cannot be confirmed a second time.
    assert_eq!(setup.emails("ann").await, vec!["ann@example.invalid"]);
    assert_eq!(setup.engine.pending_dav_redirect(&cloud()), None);
    setup
        .engine
        .confirm_dav_redirect(&cloud(), (MOVED, &setup.dav.url()))
        .await
        .expect_err("used up");
}

#[tokio::test]
async fn waiting_changes_are_not_sent_to_a_confirmed_address_but_parked_for_the_user() {
    let setup = Setup::new().await;
    setup.sync().await;
    let book = setup.book_id().await;
    redirected(&setup).await;
    // A change made offline waits in the queue.
    setup.dav.set_unavailable(true);
    setup
        .engine
        .save_contact(
            book,
            None,
            vcard("urn:uuid:eve", "Eve", "eve@example.invalid"),
        )
        .await
        .expect("saved here");
    setup.dav.set_unavailable(false);
    assert_eq!(setup.conflicts().await.len(), 0);
    setup
        .engine
        .confirm_dav_redirect(&cloud(), (MOVED, &setup.dav.url()))
        .await
        .expect("confirmed");
    // Nothing went anywhere; the change is the user's to settle, with the address named.
    let conflict = setup.single_conflict().await;
    assert!(
        matches!(&conflict.problem, DavProblem::Refused(reason) if reason.contains(MOVED)),
        "{conflict:?}"
    );
    assert_eq!(setup.dav.hrefs(&setup.book), Vec::<String>::new());
    assert_eq!(setup.emails("eve").await, vec!["eve@example.invalid"]);
}

#[tokio::test]
async fn an_edit_or_a_good_sync_settles_a_waiting_redirect() {
    let setup = Setup::new().await;
    redirected(&setup).await;
    let account = setup
        .engine
        .config()
        .dav_account(&cloud())
        .cloned()
        .expect("account");
    setup
        .engine
        .update_dav_account(account)
        .await
        .expect("edit");
    assert_eq!(setup.engine.pending_dav_redirect(&cloud()), None);

    redirected(&setup).await;
    setup.dav.set_dav_tree(true);
    setup.dav.set_well_known_redirect(&setup.dav.dav_url());
    setup.engine.sync_dav(&cloud()).await.expect("sync");
    assert_eq!(setup.engine.pending_dav_redirect(&cloud()), None);
}

#[tokio::test]
async fn waiting_changes_are_parked_before_the_new_address_is_saved() {
    let directory = TempDir::new().expect("temp dir");
    let accounts = directory.path().join("accounts.toml");
    let dav = FakeDavServer::start("ada", "secret").await;
    let mail = FakeServer::new(QRESYNC);
    mail.set_dav_passwords(Typed::new("secret"));
    let engine = Engine::from_config_file(
        &directory.path().join("data"),
        &accounts,
        FakeConnector(mail),
        EngineSettings::default(),
    )
    .expect("open engine");
    engine
        .add_dav_account(contacts_only(dav.url()))
        .await
        .expect("added");
    engine.sync_dav(&cloud()).await.expect("sync");
    let book = AddressBookId(engine.dav_accounts().await.expect("accounts")[0].address_books[0].id);
    dav.set_dav_tree(false);
    dav.set_well_known_redirect(MOVED);
    engine.sync_dav(&cloud()).await.expect_err("redirected");
    dav.set_unavailable(true);
    engine
        .save_contact(
            book,
            None,
            vcard("urn:uuid:eve", "Eve", "eve@example.invalid"),
        )
        .await
        .expect("saved here");
    dav.set_unavailable(false);

    // The accounts file cannot be saved (a folder is in its place): the new address is not
    // taken, and the waiting change is parked all the same, never replayed to the new address.
    std::fs::remove_file(&accounts).expect("remove the file");
    std::fs::create_dir(&accounts).expect("a folder instead");
    let before = engine.config().dav_account(&cloud()).cloned();
    engine
        .confirm_dav_redirect(&cloud(), (MOVED, &dav.url()))
        .await
        .expect_err("not saved");
    assert_eq!(engine.config().dav_account(&cloud()).cloned(), before);
    // The change waits as before the move: not parked, so not lost either.
    assert_eq!(
        engine.dav_conflicts().await.expect("conflicts").len(),
        0,
        "unparked again"
    );
    assert_eq!(
        engine.pending_dav_changes().await.expect("pending"),
        vec![(cloud(), 1)]
    );
    // Still waiting for the user to try again.
    assert_eq!(
        engine.pending_dav_redirect(&cloud()).as_deref(),
        Some(MOVED)
    );
}

#[tokio::test]
async fn a_redirect_is_confirmed_only_for_the_url_that_was_synced() {
    let setup = Setup::new().await;
    redirected(&setup).await;
    let error = setup
        .engine
        .confirm_dav_redirect(&cloud(), (MOVED, "https://elsewhere.example/"))
        .await
        .expect_err("another url");
    assert!(error.to_string().contains("changed"), "{error}");
    assert_eq!(
        setup.engine.pending_dav_redirect(&cloud()).as_deref(),
        Some(MOVED)
    );
}

/// The account `cloud` at `url`, syncing its address books only.
fn contacts_only(url: String) -> DavAccountConfig {
    DavAccountConfig {
        id: cloud(),
        url,
        username: "ada".to_owned(),
        contacts: true,
        calendars: false,
        insecure_plain_loopback: false,
        invitations_by: hermod_engine::InvitationsBy::default(),
        collections: hermod_engine::DavCollections::default(),
    }
}
