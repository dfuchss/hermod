//! The collections a DAV server listed, synced or not: replaced per kind and account, kept
//! when a stored collection is removed, gone with the account.

use hermod_core::AccountId;
use hermod_store::{
    CollectionKind, ContactChanges, ContactFields, ListedCollection, NewContact, Store,
};
use tempfile::TempDir;

fn account() -> AccountId {
    AccountId::new("cloud").expect("account id")
}

fn listed(remote_id: &str, name: &str) -> ListedCollection {
    ListedCollection {
        remote_id: remote_id.to_owned(),
        display_name: Some(name.to_owned()),
        color: None,
        read_only: false,
    }
}

fn open() -> (TempDir, Store) {
    let directory = TempDir::new().expect("temp dir");
    let store = Store::open(directory.path()).expect("open store");
    store.upsert_account(&account()).expect("account");
    (directory, store)
}

#[test]
fn the_listing_is_replaced_per_kind_and_kept_by_name() {
    let (_directory, mut store) = open();
    let books = [
        listed("/books/work/", "Work"),
        listed("/books/club/", "Club"),
    ];
    store
        .set_listed_collections(&account(), CollectionKind::AddressBook, &books)
        .unwrap();
    let mut holidays = listed("/calendars/holidays/", "Holidays");
    holidays.color = Some("#00ff00".to_owned());
    holidays.read_only = true;
    store
        .set_listed_collections(
            &account(),
            CollectionKind::Calendar,
            std::slice::from_ref(&holidays),
        )
        .unwrap();

    let names = |store: &Store, kind| -> Vec<String> {
        store
            .listed_collections(&account(), kind)
            .unwrap()
            .into_iter()
            .map(|collection| collection.remote_id)
            .collect()
    };
    assert_eq!(
        names(&store, CollectionKind::AddressBook),
        ["/books/club/", "/books/work/"]
    );
    assert_eq!(
        store
            .listed_collections(&account(), CollectionKind::Calendar)
            .unwrap(),
        [holidays]
    );

    // A later listing replaces the earlier one of that kind only.
    store
        .set_listed_collections(&account(), CollectionKind::AddressBook, &books[..1])
        .unwrap();
    assert_eq!(names(&store, CollectionKind::AddressBook), ["/books/work/"]);
    assert_eq!(names(&store, CollectionKind::Calendar).len(), 1);

    store.remove_account(&account()).unwrap();
    assert_eq!(
        names(&store, CollectionKind::AddressBook),
        Vec::<String>::new()
    );
    assert_eq!(
        names(&store, CollectionKind::Calendar),
        Vec::<String>::new()
    );
}

#[test]
fn removing_a_collection_drops_its_contents_and_search_but_keeps_it_listed() {
    let (_directory, mut store) = open();
    store
        .set_listed_collections(
            &account(),
            CollectionKind::AddressBook,
            &[listed("/books/club/", "Club")],
        )
        .unwrap();
    let book = store
        .upsert_address_book(&account(), "/books/club/", Some("Club"))
        .unwrap();
    store
        .apply_contact_changes(
            book,
            &ContactChanges {
                upserts: vec![NewContact {
                    remote_id: "coach.vcf".to_owned(),
                    version: "1".to_owned(),
                    vcard: "BEGIN:VCARD\r\nFN:Kirsten Holm\r\nEND:VCARD\r\n".to_owned(),
                    fields: ContactFields {
                        display_name: Some("Kirsten Holm".to_owned()),
                        emails: vec!["coach@club.example".to_owned()],
                        has_photo: false,
                    },
                }],
                removals: Vec::new(),
            },
        )
        .unwrap();
    assert_eq!(store.search_contacts("kirsten", 10).unwrap().len(), 1);

    assert!(
        store
            .remove_collection(&account(), CollectionKind::AddressBook, "/books/club/")
            .unwrap()
    );
    assert_eq!(store.address_books(&account()).unwrap(), []);
    assert_eq!(store.search_contacts("kirsten", 10).unwrap(), []);
    assert_eq!(store.search_contacts("coach", 10).unwrap(), []);
    assert_eq!(
        store
            .listed_collections(&account(), CollectionKind::AddressBook)
            .unwrap()
            .len(),
        1
    );
    // Nothing stored any more: nothing to remove.
    assert!(
        !store
            .remove_collection(&account(), CollectionKind::AddressBook, "/books/club/")
            .unwrap()
    );
    assert!(
        !store
            .remove_collection(&account(), CollectionKind::Calendar, "/books/club/")
            .unwrap()
    );
}
