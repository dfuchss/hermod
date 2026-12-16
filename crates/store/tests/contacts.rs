//! Address books and contacts in the store: opaque remote ids and versions, changes in one
//! transaction, cascades, and the prefix search behind recipient autocomplete.

use hermod_core::contacts::AddressBookId;
use hermod_core::{AccountId, Flags, Uid};
use hermod_store::{ContactChanges, ContactFields, Envelope, NewContact, NewMessage, Store};
use std::time::Instant;
use tempfile::TempDir;

fn account() -> AccountId {
    AccountId::new("cloud").expect("account id")
}

fn open_with_book() -> (TempDir, Store, AddressBookId) {
    let directory = TempDir::new().expect("temp dir");
    let store = Store::open(directory.path()).expect("open store");
    store.upsert_account(&account()).expect("account");
    let book = store
        .upsert_address_book(&account(), "/dav/books/ada/contacts/", Some("Contacts"))
        .expect("book");
    (directory, store, book)
}

fn contact(remote_id: &str, version: &str, name: &str, emails: &[&str]) -> NewContact {
    NewContact {
        remote_id: remote_id.to_owned(),
        version: version.to_owned(),
        vcard: format!("BEGIN:VCARD\r\nFN:{name}\r\nEND:VCARD\r\n"),
        fields: ContactFields {
            display_name: Some(name.to_owned()),
            emails: emails.iter().map(|email| (*email).to_owned()).collect(),
            has_photo: false,
        },
    }
}

fn upsert(store: &mut Store, book: AddressBookId, contacts: Vec<NewContact>) {
    store
        .apply_contact_changes(
            book,
            &ContactChanges {
                upserts: contacts,
                removals: Vec::new(),
            },
        )
        .expect("apply");
}

fn emails(store: &Store, query: &str) -> Vec<String> {
    store
        .search_contacts(query, 10)
        .expect("search")
        .into_iter()
        .map(|found| found.email)
        .collect()
}

#[test]
fn contacts_are_found_by_word_prefixes_of_name_and_address() {
    let (_directory, mut store, book) = open_with_book();
    upsert(
        &mut store,
        book,
        vec![
            contact(
                "a.vcf",
                "1",
                "Ada Lovelace",
                &["ada@analytical.example.invalid"],
            ),
            contact(
                "b.vcf",
                "1",
                "Charles Babbage",
                &["charles@engines.example.invalid", "cb@home.example.invalid"],
            ),
            contact("c.vcf", "1", "Ádám Kovács", &["adam@example.invalid"]),
        ],
    );
    assert_eq!(
        emails(&store, "lov"),
        vec!["ada@analytical.example.invalid"]
    );
    assert_eq!(
        emails(&store, "ENGINES"),
        vec!["charles@engines.example.invalid"]
    );
    // Diacritics are folded; several words narrow the match.
    let mut adas = emails(&store, "ada");
    adas.sort();
    assert_eq!(
        adas,
        vec!["ada@analytical.example.invalid", "adam@example.invalid"]
    );
    assert_eq!(
        emails(&store, "charles home"),
        vec!["cb@home.example.invalid"]
    );
    assert_eq!(
        emails(&store, "ada.lov"),
        vec!["ada@analytical.example.invalid"]
    );
    assert_eq!(emails(&store, "  \" * "), Vec::<String>::new());
}

#[test]
fn a_changed_contact_replaces_its_addresses_and_a_removed_one_leaves_the_search() {
    let (_directory, mut store, book) = open_with_book();
    upsert(
        &mut store,
        book,
        vec![contact("a.vcf", "1", "Ada", &["ada@old.example.invalid"])],
    );
    upsert(
        &mut store,
        book,
        vec![contact("a.vcf", "2", "Ada", &["ada@new.example.invalid"])],
    );
    assert_eq!(emails(&store, "ada"), vec!["ada@new.example.invalid"]);
    assert_eq!(
        store.contact_versions(book).expect("versions").get("a.vcf"),
        Some(&"2".to_owned())
    );
    let id = store
        .contact_by_remote_id(book, "a.vcf")
        .expect("lookup")
        .expect("stored");
    assert_eq!(
        store.contact(id).expect("contact").emails,
        vec!["ada@new.example.invalid"]
    );

    store
        .apply_contact_changes(
            book,
            &ContactChanges {
                upserts: Vec::new(),
                removals: vec!["a.vcf".to_owned()],
            },
        )
        .expect("remove");
    assert_eq!(emails(&store, "ada"), Vec::<String>::new());
    assert!(store.contact_versions(book).expect("versions").is_empty());
}

#[test]
fn address_books_keep_their_token_and_go_with_their_contacts() {
    let (_directory, mut store, book) = open_with_book();
    upsert(
        &mut store,
        book,
        vec![contact("a.vcf", "1", "Ada", &["ada@example.invalid"])],
    );
    store.set_sync_token(book, Some("token-1")).expect("token");
    let other = store
        .upsert_address_book(&account(), "/dav/books/ada/work/", Some("Work"))
        .expect("other");
    let books = store.address_books(&account()).expect("books");
    assert_eq!(books.len(), 2);
    assert_eq!(books[0].sync_token.as_deref(), Some("token-1"));
    assert_eq!(books[0].contact_count, 1);
    assert_eq!(
        store
            .address_book(other)
            .expect("other")
            .display_name
            .as_deref(),
        Some("Work")
    );

    let removed = store
        .remove_address_books_except(&account(), &["/dav/books/ada/work/".to_owned()])
        .expect("remove");
    assert_eq!(removed, 1);
    assert_eq!(emails(&store, "ada"), Vec::<String>::new());
    assert_eq!(store.address_books(&account()).expect("books").len(), 1);
}

#[test]
fn correspondents_come_from_the_headers_of_matching_mail() {
    let (_directory, store, _book) = open_with_book();
    let mut store = store;
    let inbox = store
        .upsert_mailbox(&account(), "INBOX", Some('/'))
        .expect("inbox");
    let raw = b"Subject: hi\r\n\r\nhello\r\n";
    let message = NewMessage {
        uid: Uid(1),
        flags: Flags::default(),
        internal_date: 1_700_000_000,
        envelope: Envelope {
            subject: Some("hi".to_owned()),
            from: Some("Grace Hopper <grace@navy.example.invalid>".to_owned()),
            to: Some("me@example.invalid".to_owned()),
            ..Envelope::default()
        },
        raw,
        body_text: "about grace notes",
        has_attachments: false,
    };
    store.insert_messages(inbox, &[message]).expect("insert");
    assert_eq!(
        store.correspondent_headers("gra", 10).expect("search"),
        vec![
            "Grace Hopper <grace@navy.example.invalid>".to_owned(),
            "me@example.invalid".to_owned()
        ]
    );
    // The body is not searched.
    assert_eq!(
        store.correspondent_headers("notes", 10).expect("search"),
        Vec::<String>::new()
    );
}

#[test]
fn autocomplete_over_ten_thousand_contacts_stays_fast() {
    let (_directory, mut store, book) = open_with_book();
    let contacts = (0..10_000)
        .map(|index| {
            let name = format!("Person{index} Family{}", index % 97);
            let email = format!("person{index}@company{}.example.invalid", index % 13);
            contact(&format!("{index}.vcf"), "1", &name, &[email.as_str()])
        })
        .collect();
    upsert(&mut store, book, contacts);
    let started = Instant::now();
    let found = store.search_contacts("family4", 8).expect("search");
    assert_eq!(found.len(), 8);
    assert!(
        started.elapsed().as_millis() < 100,
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn fts_syntax_in_the_query_is_taken_literally() {
    let (_directory, mut store, book) = open_with_book();
    upsert(
        &mut store,
        book,
        vec![contact(
            "a.vcf",
            "1",
            "Ada Lovelace",
            &["ada@example.invalid"],
        )],
    );
    for query in [
        "NEAR(ada lovelace)",
        "name:ada",
        "{name email}: ada",
        "-ada",
        "^ada",
        "ada*",
        "\"ada",
        "ada OR",
        "AND",
        "NOT ada",
        "a\u{0}da",
        "\u{05B0}",
        "\u{0345}",
        "\u{200B}",
        "ǅ",
        "½",
    ] {
        assert!(
            store.search_contacts(query, 10).is_ok(),
            "{query:?} must not fail"
        );
        assert!(
            store.correspondent_headers(query, 10).is_ok(),
            "{query:?} must not fail"
        );
    }
    assert_eq!(emails(&store, "name:ada"), Vec::<String>::new());
    assert_eq!(emails(&store, "^ada"), vec!["ada@example.invalid"]);
}

#[test]
fn the_list_marks_the_contacts_the_engine_found_a_photo_in() {
    let (_directory, mut store, book) = open_with_book();
    let mut with = contact("ann.vcf", "1", "Ann", &[]);
    with.fields.has_photo = true;
    let without = contact("bob.vcf", "1", "Bob", &[]);
    upsert(&mut store, book, vec![with.clone(), without]);
    let marks = |store: &Store| -> Vec<_> {
        store
            .contact_entries(book)
            .expect("entries")
            .into_iter()
            .map(|entry| (entry.display_name.unwrap_or_default(), entry.has_photo))
            .collect()
    };
    assert_eq!(
        marks(&store),
        [("Ann".to_owned(), true), ("Bob".to_owned(), false)]
    );
    // A changed contact takes the new mark, from a sync step and from an edit alike.
    with.fields.has_photo = false;
    upsert(&mut store, book, vec![with.clone()]);
    assert_eq!(
        marks(&store),
        [("Ann".to_owned(), false), ("Bob".to_owned(), false)]
    );
    let ann = store
        .contact_by_remote_id(book, "ann.vcf")
        .unwrap()
        .unwrap();
    with.fields.has_photo = true;
    store.update_contact(ann, &with).unwrap();
    assert_eq!(
        marks(&store),
        [("Ann".to_owned(), true), ("Bob".to_owned(), false)]
    );
    // A mark found to be false is taken back, unless the contact was stored again meanwhile.
    let vcard = with.vcard.clone();
    assert!(
        !store
            .clear_has_photo(ann, "an older version", &vcard)
            .unwrap()
    );
    // Same version, another vCard: an edit or a replay stored it.
    assert!(
        !store
            .clear_has_photo(ann, "1", "BEGIN:VCARD\r\nEND:VCARD\r\n")
            .unwrap()
    );
    assert_eq!(
        marks(&store),
        [("Ann".to_owned(), true), ("Bob".to_owned(), false)]
    );
    assert!(store.clear_has_photo(ann, "1", &vcard).unwrap());
    assert_eq!(
        marks(&store),
        [("Ann".to_owned(), false), ("Bob".to_owned(), false)]
    );
}

#[test]
fn every_store_has_the_local_address_book_and_keeps_it() {
    let (_directory, store, book) = open_with_book();
    let local = store.local_address_book().expect("Local");
    assert_eq!(local.account.as_str(), hermod_protocol::LOCAL_ACCOUNT);
    assert_eq!(local.remote_id, hermod_protocol::LOCAL_ADDRESS_BOOK);
    assert_eq!(local.display_name.as_deref(), Some("Local"));
    assert!(!local.read_only);
    assert_ne!(local.id, book);
    // Neither it nor its account can be removed; its contacts can.
    assert!(store.remove_account(&local.account).is_err());
    let id = store
        .insert_contact(
            local.id,
            &contact("local:1", "1", "Grace", &["Grace@Navy.example"]),
        )
        .expect("insert");
    assert_eq!(emails(&store, "grace"), ["Grace@Navy.example"]);
    store.remove_contact(id).expect("remove");
    assert_eq!(store.local_address_book().expect("Local").contact_count, 0);
}

#[test]
fn contacts_are_found_by_an_address_in_any_case() {
    let (_directory, mut store, book) = open_with_book();
    upsert(
        &mut store,
        book,
        vec![
            contact(
                "a",
                "1",
                "Ada",
                &["ada@example.org", "Lovelace@Example.org"],
            ),
            contact("b", "1", "Ada Work", &["ada@example.org"]),
        ],
    );
    let ada = store
        .contact_by_remote_id(book, "a")
        .expect("a")
        .expect("Ada");
    let work = store
        .contact_by_remote_id(book, "b")
        .expect("b")
        .expect("Ada Work");
    assert_eq!(
        store
            .contacts_with_email(" LOVELACE@example.org ")
            .expect("found"),
        [ada]
    );
    assert_eq!(
        store.contacts_with_email("ada@example.org").expect("found"),
        [ada, work]
    );
    assert_eq!(
        store.contacts_with_email("eve@example.org").expect("none"),
        Vec::<hermod_core::contacts::ContactId>::new()
    );
}

#[test]
fn compacting_keeps_contact_search_working() {
    let (_directory, mut store, book) = open_with_book();
    upsert(
        &mut store,
        book,
        vec![
            contact("a", "1", "Ada Lovelace", &["ada@example.org"]),
            contact("b", "1", "Bertrand Gone", &["bertrand@example.org"]),
        ],
    );
    let gone = store
        .contacts_with_email("bertrand@example.org")
        .expect("lookup");
    for id in gone {
        store.remove_contact(id).expect("remove");
    }

    store.compact().expect("compact");

    assert_eq!(emails(&store, "ada"), ["ada@example.org"]);
    assert_eq!(emails(&store, "bertrand"), Vec::<String>::new());
}
