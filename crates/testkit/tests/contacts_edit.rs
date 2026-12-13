//! Contacts editing (V1-a) through the engine against a real Nextcloud and Radicale: create,
//! edit and delete queued and replayed guarded by the version; an edit made while the server
//! is down replayed when it is back; a 412 settled with "Keep mine" (merged per field and per
//! list item) or "Take theirs", a contact deleted on the server, a read-only address book
//! shared by another user; and vCard 3 and 4 round trips with groups, photos and non-ASCII
//! text whose untouched lines the server keeps byte for byte. Other clients' changes are made
//! with `curl` in the container.
//!
//! `scripts/integration.sh contacts_edit` (it removes the containers afterwards)
#![cfg(feature = "it")]

use hermod_engine::fake::{FakeConnector, FakeServer, PLAIN};
use hermod_engine::{
    AddressBookId, ConflictChoice, ContactCard, ContactId, DavAccountConfig, DavConflict,
    DavProblem, Engine, EngineSettings, Error, LabeledValue, PostalAddress,
};
use hermod_testkit::accounts::{Passwords, account_id};
use hermod_testkit::dav::{self, DavServer, USER};
use tempfile::TempDir;

fn vcard(uid: &str, name: &str, email: &str, extra: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nPRODID:-//hermod-testkit//EN\r\nUID:{uid}\r\nFN:{name}\r\n\
         N:{name};;;;\r\nEMAIL:{email}\r\n{extra}END:VCARD\r\n"
    )
}

fn email(value: &str) -> LabeledValue {
    LabeledValue {
        label: None,
        value: value.to_owned(),
    }
}

/// The path of a remote id (a URL or a path).
fn path_of(id: &str) -> String {
    match id.strip_prefix("http://") {
        Some(rest) => rest
            .find('/')
            .map_or_else(|| "/".to_owned(), |slash| rest[slash..].to_owned()),
        None => id.to_owned(),
    }
}

/// The name (without `.vcf`) of a remote id.
fn name_of(id: &str) -> String {
    let file = id.rsplit('/').next().unwrap_or(id);
    file.strip_suffix(".vcf").unwrap_or(file).to_owned()
}

/// An engine with a DAV account (contacts only) on the server, on a temporary directory.
struct Setup<'a> {
    server: &'a DavServer,
    _data: TempDir,
    engine: Engine<FakeConnector>,
}

impl<'a> Setup<'a> {
    async fn new(server: &'a DavServer) -> Self {
        let data = TempDir::new().expect("temp dir");
        let mail = FakeServer::new(PLAIN);
        mail.set_dav_passwords(Passwords::new(&server.password));
        let account = DavAccountConfig {
            id: account_id(),
            url: server.url(),
            username: USER.to_owned(),
            contacts: true,
            calendars: false,
            insecure_plain_loopback: false,
            invitations_by: hermod_engine::InvitationsBy::default(),
            collections: hermod_engine::DavCollections::default(),
        };
        let engine = Engine::open(
            data.path(),
            Vec::new(),
            FakeConnector(mail),
            EngineSettings::default(),
        )
        .expect("open engine")
        .with_dav_accounts(vec![account])
        .expect("DAV account");
        let setup = Self {
            server,
            _data: data,
            engine,
        };
        setup.sync().await;
        setup
    }

    async fn sync(&self) {
        self.engine.sync_dav(&account_id()).await.expect("sync");
    }

    async fn replay(&self) {
        self.engine.replay_dav(&account_id()).await.expect("replay");
    }

    /// The writable address book named `Contacts` (the default one).
    async fn book(&self) -> AddressBookId {
        let accounts = self.engine.dav_accounts().await.expect("accounts");
        let books = &accounts[0].address_books;
        let book = books
            .iter()
            .find(|book| book.name == "Contacts" && !book.read_only);
        AddressBookId(book.unwrap_or_else(|| panic!("Contacts in {books:?}")).id)
    }

    async fn contact_named(&self, name: &str) -> ContactId {
        let entries = self.engine.contact_list().await.expect("list");
        let entry = entries
            .iter()
            .find(|entry| entry.name.as_deref() == Some(name));
        ContactId(
            entry
                .unwrap_or_else(|| panic!("{name} not in {entries:?}"))
                .id,
        )
    }

    async fn card(&self, contact: ContactId) -> ContactCard {
        self.engine
            .contact_details(contact)
            .await
            .expect("details")
            .card
    }

    /// The server path of the stored contact.
    async fn path(&self, contact: ContactId) -> String {
        path_of(
            &self
                .engine
                .contact(contact)
                .await
                .expect("stored")
                .remote_id,
        )
    }

    async fn single_conflict(&self) -> DavConflict {
        let mut conflicts = self.engine.dav_conflicts().await.expect("conflicts");
        assert_eq!(conflicts.len(), 1, "{conflicts:?}");
        conflicts.remove(0)
    }

    async fn resolve(&self, conflict: &DavConflict, choice: ConflictChoice) {
        self.engine
            .resolve_dav_conflict(conflict.id, choice)
            .await
            .expect("resolve");
        self.replay().await;
        assert_eq!(
            self.engine.dav_conflicts().await.expect("conflicts"),
            Vec::new()
        );
    }

    /// Puts `card` as `<uid>.vcf` (another client) and syncs it in; returns the contact.
    async fn seeded(&self, uid: &str, card: &str, name: &str) -> ContactId {
        self.server.put_contact(uid, card).await;
        self.sync().await;
        self.contact_named(name).await
    }

    async fn shutdown(self) {
        self.engine.shutdown().await;
    }
}

/// Every one of `expected` is in `text`.
fn assert_has(text: &str, expected: &[&str]) {
    let missing: Vec<&&str> = expected
        .iter()
        .filter(|item| !text.contains(**item))
        .collect();
    assert!(missing.is_empty(), "{missing:?} missing:\n{text}");
}

impl Setup<'_> {
    /// Changes the contact in the editor with `edit` and saves it (here; queued for the server).
    async fn edit(&self, contact: ContactId, edit: impl FnOnce(&mut ContactCard)) {
        let mut card = self.card(contact).await;
        edit(&mut card);
        self.engine
            .update_contact(contact, &card)
            .await
            .expect("saved here");
    }

    async fn pending(&self) -> Vec<(hermod_engine::AccountId, usize)> {
        self.engine.pending_dav_changes().await.expect("pending")
    }
}

/// A contact made in the editor arrives on the server, an edit replaces it there, another
/// client's edit comes back with the next sync, and a deletion removes it.
async fn creates_edits_and_deletes(server: &DavServer, prefix: &str) {
    let setup = Setup::new(server).await;
    let name = format!("Zoë Ünal {prefix}");
    let card = ContactCard {
        formatted_name: name.clone(),
        emails: vec![email("zoe@example.org")],
        ..ContactCard::default()
    };
    let contact = setup
        .engine
        .create_contact(setup.book().await, &card)
        .await
        .expect("create");
    setup.replay().await;
    let path = setup.path(contact).await;
    // calcard marks vCard 3 lines with non-ASCII text with CHARSET=UTF-8.
    assert_has(&server.get(&path).await, &[&name, "zoe@example.org"]);
    edits_and_deletes(&setup, contact, &path).await;
    setup.shutdown().await;
}

async fn edits_and_deletes(setup: &Setup<'_>, contact: ContactId, path: &str) {
    let server = setup.server;
    setup
        .edit(contact, |card| {
            card.emails.push(email("zoe@work.example.org"));
            "Grüße aus Köln".clone_into(&mut card.note);
        })
        .await;
    setup.replay().await;
    let text = server.get(path).await;
    assert_has(&text, &["zoe@work.example.org", "Grüße aus Köln"]);

    let theirs = text.replace("Grüße aus Köln", "Changed elsewhere");
    server.put_contact(&name_of(path), &theirs).await;
    setup.sync().await;
    assert_eq!(setup.card(contact).await.note, "Changed elsewhere");

    setup.engine.delete_contact(contact).await.expect("delete");
    setup.replay().await;
    assert!(!server.exists(path).await, "{path} is still there");
    assert_eq!(setup.pending().await, []);
}

/// While the server is down (maintenance mode: 503), a new contact and an edit wait; both
/// reach the server when it is back.
async fn replays_offline_edits(server: &DavServer, prefix: &str) {
    let setup = Setup::new(server).await;
    let uid = format!("{prefix}-otto");
    let existing = setup
        .seeded(&uid, &vcard(&uid, "Otto", "otto@example.org", ""), "Otto")
        .await;
    let created = edit_while_down(&setup, existing, prefix).await;
    setup.replay().await;
    assert_has(&server.get(&setup.path(created).await).await, &["Olivia"]);
    let otto = server.get(&server.contact_path(&uid)).await;
    assert_has(&otto, &["otto@new.example.org"]);
    assert_eq!(setup.pending().await, []);
    setup.shutdown().await;
}

/// Creates a contact and edits `existing` while the server is down; returns the new one.
async fn edit_while_down(setup: &Setup<'_>, existing: ContactId, prefix: &str) -> ContactId {
    let server = setup.server;
    server.set_maintenance(true).await;
    let olivia = format!("{prefix}-olivia");
    let created = setup
        .engine
        .save_contact(
            setup.book().await,
            None,
            vcard(&olivia, "Olivia", "olivia@example.org", ""),
        )
        .await
        .expect("saved here while the server is down");
    setup
        .edit(existing, |card| {
            card.emails = vec![email("otto@new.example.org")];
        })
        .await;
    let failed = setup.engine.replay_dav(&account_id()).await;
    server.set_maintenance(false).await;
    assert!(failed.is_err(), "{failed:?}");
    let details = setup.engine.contact_details(created).await;
    assert!(details.expect("details").pending);
    assert_eq!(setup.engine.dav_conflicts().await.expect("conflicts"), []);
    created
}

/// "Keep mine" after a 412: my email change and their note, phone and added email all stay.
/// (Their change comes first: saving here nudges the replay at once.)
async fn keep_mine_merges_per_field_and_item(server: &DavServer, prefix: &str) {
    let setup = Setup::new(server).await;
    let uid = format!("{prefix}-mona");
    let extra = "EMAIL:mona@old.example.org\r\nNOTE:Old\r\n";
    let base = vcard(&uid, "Mona", "mona@example.org", extra);
    let contact = setup.seeded(&uid, &base, "Mona").await;
    let theirs = vcard(
        &uid,
        "Mona",
        "mona@example.org",
        "EMAIL:mona@old.example.org\r\nEMAIL:mona@theirs.example.org\r\nNOTE:Their note\r\n\
         TEL:+49 30 1234\r\nX-THEIRS:kept\r\n",
    );
    server.put_contact(&uid, &theirs).await;
    setup
        .edit(contact, |card| {
            card.emails
                .retain(|item| item.value != "mona@old.example.org");
            card.emails.push(email("mona@mine.example.org"));
        })
        .await;
    setup.replay().await;
    let conflict = setup.single_conflict().await;
    assert_eq!(conflict.problem, DavProblem::ChangedThere);
    assert!(conflict.keeps_their_changes);
    setup.resolve(&conflict, ConflictChoice::KeepMine).await;
    assert_merged(&server.get(&server.contact_path(&uid)).await);
    setup.sync().await;
    assert_eq!(setup.card(contact).await.note, "Their note");
    setup.shutdown().await;
}

fn assert_merged(saved: &str) {
    assert_has(
        saved,
        &[
            "mona@example.org",
            "mona@mine.example.org",
            "mona@theirs.example.org",
            "NOTE:Their note",
            "TEL:+49 30 1234",
            "X-THEIRS:kept",
        ],
    );
    assert!(!saved.contains("mona@old.example.org"), "{saved}");
}

/// "Take theirs" after a 412: my edit goes, their version is shown and stays on the server.
async fn take_theirs_drops_my_edit(server: &DavServer, prefix: &str) {
    let setup = Setup::new(server).await;
    let uid = format!("{prefix}-tara");
    let contact = setup
        .seeded(&uid, &vcard(&uid, "Tara", "tara@example.org", ""), "Tara")
        .await;
    let theirs = vcard(&uid, "Tara", "tara@example.org", "NOTE:Theirs\r\n");
    server.put_contact(&uid, &theirs).await;
    setup
        .edit(contact, |card| "Mine".clone_into(&mut card.note))
        .await;
    setup.replay().await;
    let conflict = setup.single_conflict().await;
    setup.resolve(&conflict, ConflictChoice::TakeTheirs).await;
    assert_eq!(setup.card(contact).await.note, "Theirs");
    let saved = server.get(&server.contact_path(&uid)).await;
    assert_has(&saved, &["NOTE:Theirs"]);
    assert!(!saved.contains("Mine"), "{saved}");
    setup.shutdown().await;
}

/// An edit of a contact someone deleted on the server: "Keep mine" makes it anew there; a
/// deletion of a contact they changed: "Take theirs" brings it back here.
async fn settles_deletions(server: &DavServer, prefix: &str) {
    let setup = Setup::new(server).await;
    let (contact, path) = keep_mine_makes_it_anew(&setup, prefix).await;
    take_theirs_brings_it_back(&setup, contact, &path).await;
    setup.shutdown().await;
}

/// Edits a contact they deleted and keeps mine; returns it and its new path.
async fn keep_mine_makes_it_anew(setup: &Setup<'_>, prefix: &str) -> (ContactId, String) {
    let server = setup.server;
    let uid = format!("{prefix}-dora");
    let contact = setup
        .seeded(&uid, &vcard(&uid, "Dora", "dora@example.org", ""), "Dora")
        .await;
    server.delete_contact(&uid).await;
    setup
        .edit(contact, |card| "Still here".clone_into(&mut card.note))
        .await;
    setup.replay().await;
    let conflict = setup.single_conflict().await;
    assert_eq!(conflict.problem, DavProblem::DeletedThere);
    setup.resolve(&conflict, ConflictChoice::KeepMine).await;
    let path = setup.path(contact).await;
    assert_has(&server.get(&path).await, &["Still here"]);
    (contact, path)
}

/// Deletes a contact they changed and takes theirs.
async fn take_theirs_brings_it_back(setup: &Setup<'_>, contact: ContactId, path: &str) {
    let server = setup.server;
    let theirs = server
        .get(path)
        .await
        .replace("Still here", "Changed there");
    server.put_contact(&name_of(path), &theirs).await;
    setup.engine.delete_contact(contact).await.expect("delete");
    setup.replay().await;
    let conflict = setup.single_conflict().await;
    assert!(conflict.deletion);
    setup.resolve(&conflict, ConflictChoice::TakeTheirs).await;
    let back = setup.contact_named("Dora").await;
    assert_eq!(setup.card(back).await.note, "Changed there");
    assert!(server.exists(path).await);
}

async fn settles_conflicts(server: &DavServer, prefix: &str) {
    keep_mine_merges_per_field_and_item(server, prefix).await;
    take_theirs_drops_my_edit(server, prefix).await;
    settles_deletions(server, prefix).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_contacts_are_created_edited_and_deleted() {
    creates_edits_and_deletes(&*dav::nextcloud().await, "crud").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn radicale_contacts_are_created_edited_and_deleted() {
    creates_edits_and_deletes(&*dav::radicale().await, "crud").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_contact_edits_made_while_it_is_down_are_replayed() {
    replays_offline_edits(&*dav::nextcloud().await, "offline").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_contact_conflicts_are_settled() {
    settles_conflicts(&*dav::nextcloud().await, "conflict").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn radicale_contact_conflicts_are_settled() {
    settles_conflicts(&*dav::radicale().await, "conflict").await;
}

const SHARED_EVENT: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//hermod-testkit//EN\r\n\
    BEGIN:VEVENT\r\nUID:shared-event\r\nDTSTAMP:20260101T000000Z\r\n\
    DTSTART:20260310T100000Z\r\nDTEND:20260310T110000Z\r\nSUMMARY:Bea's event\r\n\
    END:VEVENT\r\nEND:VCALENDAR\r\n";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_address_books_shared_read_only_refuse_changes() {
    let server = dav::nextcloud().await;
    server
        .share_read_only(
            &vcard("shared-bea", "Bea Shared", "bea@example.org", ""),
            SHARED_EVENT,
        )
        .await;
    let setup = Setup::new(&server).await;
    let accounts = setup.engine.dav_accounts().await.expect("accounts");
    let shared = accounts[0]
        .address_books
        .iter()
        .find(|book| book.read_only)
        .unwrap_or_else(|| panic!("a read-only book in {:?}", accounts[0].address_books));
    let contact = setup.contact_named("Bea Shared").await;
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
            AddressBookId(shared.id),
            None,
            vcard("shared-new", "New", "new@example.org", ""),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&refused, Error::DavChange(why) if why.contains("read-only")),
        "{refused}"
    );
    let mut card = setup.card(contact).await;
    card.note = "Mine".to_owned();
    assert!(matches!(
        setup.engine.update_contact(contact, &card).await,
        Err(Error::DavChange(_))
    ));
    assert!(matches!(
        setup.engine.delete_contact(contact).await,
        Err(Error::DavChange(_))
    ));
    assert_eq!(
        setup.engine.pending_dav_changes().await.expect("pending"),
        []
    );
    setup.shutdown().await;
}

/// A tiny PNG (1x1), base64.
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

/// A vCard 3 of Apple Contacts with the FN `name`.
fn vcard3_with_groups(uid: &str, name: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nPRODID:-//Apple Inc.//macOS 15.0//EN\r\nUID:{uid}\r\n\
         N:Müller;Jürgen;;Dr.;\r\nFN:{name}\r\nORG:Bäckerei Müller;Backstube\r\n\
         item1.EMAIL;type=INTERNET;type=pref:juergen@bäckerei.example\r\n\
         item1.X-ABLabel:_$!<Other>!$_\r\n\
         item2.TEL;type=pref:+49 221 555 0199\r\nitem2.X-ABLabel:Laden\r\n\
         item3.ADR;type=HOME:;;Straße der Einheit 1;Köln;;50667;Deutschland\r\n\
         item3.X-ABADR:de\r\nNOTE:Brötchen ab 6 Uhr\\, sonntags zu.\r\n\
         PHOTO;ENCODING=b;TYPE=PNG:{PNG}\r\nX-SOCIALPROFILE;type=mastodon:https://mastodon.example/@j\r\n\
         CATEGORIES:Läden,Köln\r\nEND:VCARD\r\n"
    )
}

/// A vCard 4 with the FN `name`.
fn vcard4_with_groups(uid: &str, name: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:4.0\r\nPRODID:-//hermod-testkit//EN\r\nUID:{uid}\r\nKIND:individual\r\n\
         FN:{name}\r\nN:Kierkegård;Søren;;;\r\n\
         work.EMAIL;TYPE=work;PREF=1:soren@example.dk\r\nwork.X-ABLabel:Arbejde\r\n\
         TEL;VALUE=uri;TYPE=cell:tel:+45-1234-5678\r\n\
         PHOTO:data:image/png;base64,{PNG}\r\nNOTE:Ærlig talt – 日本語 too\r\n\
         X-CUSTOM;X-PARAM=æøå:værdi\r\nEND:VCARD\r\n"
    )
}

/// The content lines of a vCard, each with its folded continuation lines.
fn lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for line in text.split("\r\n").filter(|line| !line.is_empty()) {
        match lines.last_mut() {
            Some(last) if line.starts_with([' ', '\t']) => {
                last.push_str("\r\n");
                last.push_str(line);
            }
            _ => lines.push(line.to_owned()),
        }
    }
    lines
}

/// The server's copy before and after an edit of `property` in Hermod: every other line is
/// there byte for byte.
fn assert_untouched_lines_kept(before: &str, after: &str, property: &str) {
    let kept = lines(after);
    for line in lines(before) {
        let name = line.split([';', ':']).next().unwrap_or_default();
        let name = name.rsplit_once('.').map_or(name, |(_, name)| name);
        if name.eq_ignore_ascii_case(property) {
            continue;
        }
        assert!(kept.contains(&line), "{line:?} changed:\n{after}");
    }
}

/// A vCard written by another client: shown with its photo and non-ASCII names, and an edit
/// of the note leaves every other line on the server as it was.
async fn round_trips(server: &DavServer, uid: &str, card: &str, name: &str) {
    server.put_contact(uid, card).await;
    let path = server.contact_path(uid);
    let before = stored(server, &path, card).await;
    let setup = Setup::new(server).await;
    let contact = setup.contact_named(name).await;
    let details = setup.engine.contact_details(contact).await;
    let photo = details.expect("details").photo.unwrap_or_default();
    assert!(photo.starts_with("data:image/png;base64,"), "{photo}");
    let note = "Neu: ÄÖÜ ß – ✓";
    setup
        .edit(contact, |card| note.clone_into(&mut card.note))
        .await;
    setup.replay().await;
    assert_eq!(setup.pending().await, []);
    let after = stored(server, &path, card).await;
    assert_has(&after, &[note]);
    assert_untouched_lines_kept(&before, &after, "NOTE");
    let card = setup.card(contact).await;
    setup.shutdown().await;
    reads_the_same(server, name, &card).await;
}

/// The card at `path` as the server stores it, in the version of `original`: Nextcloud
/// converts to vCard 3 unless asked for another.
async fn stored(server: &DavServer, path: &str, original: &str) -> String {
    let four = original.contains("VERSION:4.0");
    let accept: &[(&str, &str)] = if four {
        &[("Accept", "text/vcard; version=4.0")]
    } else {
        &[]
    };
    let (status, text) = server.get_with(path, accept).await;
    assert_eq!(status, 200, "{text}");
    if four {
        assert_has(&text, &["VERSION:4.0", "KIND:individual"]);
    }
    text
}

/// A fresh engine reads `card` back from the server.
async fn reads_the_same(server: &DavServer, name: &str, card: &ContactCard) {
    let fresh = Setup::new(server).await;
    let again = fresh.contact_named(name).await;
    assert_eq!(&fresh.card(again).await, card);
    fresh.shutdown().await;
}

async fn round_trips_vcard_3_and_4(server: &DavServer, prefix: &str) {
    let three = format!("{prefix}-three");
    let name = "Dr. Jürgen Müller";
    round_trips(server, &three, &vcard3_with_groups(&three, name), name).await;
    server.delete_contact(&three).await;
    let four = format!("{prefix}-four");
    let name = "Søren Kierkegård";
    round_trips(server, &four, &vcard4_with_groups(&four, name), name).await;
    server.delete_contact(&four).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_keeps_untouched_vcard_lines_byte_for_byte() {
    round_trips_vcard_3_and_4(&*dav::nextcloud().await, "trip").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn radicale_keeps_untouched_vcard_lines_byte_for_byte() {
    round_trips_vcard_3_and_4(&*dav::radicale().await, "trip").await;
}

/// Grouped properties of another client edited: the changed lines keep their group (so the
/// group's label still belongs to them), a yearless birthday and a new address are stored
/// in a form the server takes and a fresh engine reads back.
async fn edits_grouped_and_dated_fields(server: &DavServer, uid: &str, card: &Grouped<'_>) {
    let Grouped { text, name, group } = *card;
    server.put_contact(uid, text).await;
    let setup = Setup::new(server).await;
    let contact = setup.contact_named(name).await;
    setup
        .edit(contact, |card| {
            "changed@example.org".clone_into(&mut card.emails[0].value);
            "+49 221 555 0100".clone_into(&mut card.phones[0].value);
            card.birthday = Some("--12-09".to_owned());
            card.addresses.push(PostalAddress {
                label: Some("work".to_owned()),
                street: "Hauptstraße 5".to_owned(),
                locality: "Köln".to_owned(),
                region: String::new(),
                postal_code: "50667".to_owned(),
                country: "Deutschland".to_owned(),
            });
        })
        .await;
    setup.replay().await;
    let after = stored(server, &server.contact_path(uid), text).await;
    let grouped = lines(&after);
    let group_of = |value: &str| {
        let line = grouped.iter().find(|line| line.contains(value));
        let line = line.unwrap_or_else(|| panic!("{value} missing:\n{after}"));
        line.split_once('.').map(|(group, _)| group.to_owned())
    };
    assert_eq!(group_of("changed@example.org").as_deref(), Some(group));
    assert_has(&after, &["Hauptstraße 5", "--1209"]);
    let card = setup.card(contact).await;
    setup.shutdown().await;
    reads_the_same(server, name, &card).await;
    server.delete_contact(uid).await;
}

/// A vCard with grouped properties: its text, its FN and the group of its first email.
#[derive(Clone, Copy)]
struct Grouped<'a> {
    text: &'a str,
    name: &'a str,
    group: &'a str,
}

async fn edits_grouped_fields_of_vcard_3_and_4(server: &DavServer, prefix: &str) {
    let three = format!("{prefix}-three");
    // Other names than the byte-for-byte tests, which run at the same time on the same server.
    let name = "Dr. Jürgen Müller-Lang";
    let text = vcard3_with_groups(&three, name);
    let card = Grouped {
        text: &text,
        name,
        group: "item1",
    };
    edits_grouped_and_dated_fields(server, &three, &card).await;
    let four = format!("{prefix}-four");
    let name = "Søren Aabye Kierkegård";
    let text = vcard4_with_groups(&four, name);
    let card = Grouped {
        text: &text,
        name,
        group: "work",
    };
    edits_grouped_and_dated_fields(server, &four, &card).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn nextcloud_keeps_groups_of_edited_vcard_lines() {
    edits_grouped_fields_of_vcard_3_and_4(&*dav::nextcloud().await, "group").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn radicale_keeps_groups_of_edited_vcard_lines() {
    edits_grouped_fields_of_vcard_3_and_4(&*dav::radicale().await, "group").await;
}
