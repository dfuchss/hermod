//! Moving contacts and events to another address book or calendar, in the same DAV account and
//! to another one, against two in-process fake DAV servers: the copy is made in the target
//! before the original is deleted, offline and after a failure in between at most both
//! copies are left, never neither; a conflict waits for the user; the UID stays; waiting edits
//! go along; read-only collections and events with attendees do not move.

use chrono::Datelike;
use hermod_engine::fake::{FakeConnector, FakeDavServer, FakeServer, QRESYNC};
use hermod_engine::{
    AccountId, AddressBookId, AgendaQuery, CalendarId, ConflictChoice, ContactId, DavAccountConfig,
    DavConflict, DavProblem, Engine, EngineSettings, Error, EventId, PasswordSource,
};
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

fn vcard(uid: &str, name: &str) -> String {
    format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\nEND:VCARD\r\n")
}

fn year() -> i32 {
    chrono::Utc::now().year() + 1
}

/// A weekly series of next year with a moved second instance.
fn series() -> String {
    let year = year();
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\nUID:series\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART:{year}0310T090000Z\r\nDTEND:{year}0310T100000Z\r\n\
         RRULE:FREQ=WEEKLY;COUNT=4\r\nSUMMARY:Planning\r\nEND:VEVENT\r\n\
         BEGIN:VEVENT\r\nUID:series\r\nDTSTAMP:20260101T000000Z\r\n\
         RECURRENCE-ID:{year}0317T090000Z\r\nDTSTART:{year}0317T140000Z\r\n\
         DTEND:{year}0317T150000Z\r\nSUMMARY:Planning (afternoon)\r\nEND:VEVENT\r\n\
         END:VCALENDAR\r\n"
    )
}

/// An event someone else organizes, with the user as an attendee.
fn invitation() -> String {
    let year = year();
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\nUID:invited\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART:{year}0402T090000Z\r\nDTEND:{year}0402T100000Z\r\nSUMMARY:Review\r\n\
         ORGANIZER:mailto:boss@example.invalid\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:ada@example.invalid\r\nEND:VEVENT\r\n\
         END:VCALENDAR\r\n"
    )
}

/// Two DAV accounts on two servers: `cloud` (user ada, with a second address book Friends and
/// a second calendar Work) and `office` (user ben).
struct Setup {
    _directory: TempDir,
    cloud: FakeDavServer,
    office: FakeDavServer,
    engine: Engine<FakeConnector>,
}

fn account(name: &str, user: &str, server: &FakeDavServer) -> DavAccountConfig {
    DavAccountConfig {
        id: id(name),
        url: server.url(),
        username: user.to_owned(),
        contacts: true,
        calendars: true,
        insecure_plain_loopback: false,
        invitations_by: hermod_engine::InvitationsBy::default(),
        collections: hermod_engine::DavCollections::default(),
    }
}

impl Setup {
    async fn new() -> Self {
        let directory = TempDir::new().expect("temp dir");
        let cloud = FakeDavServer::start("ada", "secret").await;
        let office = FakeDavServer::start("ben", "secret").await;
        cloud.add_address_book("friends", "Friends");
        cloud.add_calendar("work", "Work", None, &["VEVENT"]);
        let mail = FakeServer::new(QRESYNC);
        mail.set_dav_passwords(Arc::new(Password));
        let accounts = vec![
            account("cloud", "ada", &cloud),
            account("office", "ben", &office),
        ];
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
            cloud,
            office,
            engine,
        }
    }

    /// Syncs both accounts.
    async fn sync(&self) {
        for name in ["cloud", "office"] {
            self.engine.sync_dav(&id(name)).await.expect("sync");
        }
    }

    async fn replay(&self, name: &str) {
        self.engine.replay_dav(&id(name)).await.expect("replay");
    }

    async fn book(&self, account: &str, name: &str) -> AddressBookId {
        let accounts = self.engine.dav_accounts().await.expect("accounts");
        accounts
            .iter()
            .filter(|summary| summary.id == account)
            .flat_map(|summary| &summary.address_books)
            .find(|book| book.name == name)
            .map_or_else(
                || panic!("no address book {name} in {account}"),
                |book| AddressBookId(book.id),
            )
    }

    async fn calendar(&self, account: &str, name: &str) -> CalendarId {
        let accounts = self.engine.dav_accounts().await.expect("accounts");
        accounts
            .iter()
            .filter(|summary| summary.id == account)
            .flat_map(|summary| &summary.calendars)
            .find(|calendar| calendar.name == name)
            .map_or_else(
                || panic!("no calendar {name} in {account}"),
                |calendar| CalendarId(calendar.id),
            )
    }

    /// The contacts here as (address book, name).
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

    /// The events of next year here as (event, calendar), one per event.
    async fn events(&self) -> Vec<(i64, i64)> {
        let start = chrono::NaiveDate::from_ymd_opt(year(), 1, 1)
            .and_then(|date| date.and_hms_opt(0, 0, 0))
            .expect("date")
            .and_utc()
            .timestamp();
        let end = start + 366 * 86_400;
        let query = AgendaQuery {
            start,
            end,
            local_start: start,
            local_end: end,
        };
        let mut events: Vec<(i64, i64)> = self
            .engine
            .agenda(query)
            .await
            .expect("agenda")
            .into_iter()
            .map(|item| (item.event, item.calendar))
            .collect();
        events.sort_unstable();
        events.dedup();
        events
    }

    async fn conflicts(&self) -> Vec<DavConflict> {
        self.engine.dav_conflicts().await.expect("conflicts")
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
}

fn contacts_of(user: &str) -> String {
    format!("{ROOT}addressbooks/users/{user}/contacts/")
}

fn friends() -> String {
    format!("{ROOT}addressbooks/users/ada/friends/")
}

/// The cloud server has Eve in Contacts, synced.
async fn with_eve() -> (Setup, String) {
    let setup = Setup::new().await;
    let href = setup
        .cloud
        .put(&contacts_of("ada"), "eve.vcf", &vcard("eve", "Eve"));
    setup.sync().await;
    (setup, href)
}

#[tokio::test]
async fn a_contact_moved_to_another_account_is_deleted_only_once_the_copy_is_saved() {
    let (setup, original) = with_eve().await;
    let target = setup.book("office", "Contacts").await;
    setup.office.set_unavailable(true);
    let copy = setup
        .engine
        .move_contact(setup.contact("Eve").await, target)
        .await
        .expect("move");
    // Here at once: only the copy, in the target.
    assert_eq!(setup.contacts().await, vec![(target.0, "Eve".to_owned())]);
    assert!(setup.engine.replay_dav(&id("office")).await.is_err());
    // The source's deletion waits for the copy.
    setup.replay("cloud").await;
    assert!(setup.cloud.data(&original).is_some());

    setup.office.set_unavailable(false);
    setup.replay("office").await;
    let saved = setup.engine.contact(copy).await.expect("copy").remote_id;
    assert!(
        setup
            .office
            .data(&saved)
            .expect("the copy is on the target")
            .contains("UID:eve")
    );
    setup.replay("cloud").await;
    assert_eq!(setup.cloud.data(&original), None);
    assert_eq!(setup.pending().await, 0);
    assert_eq!(setup.conflicts().await, Vec::new());
    setup.sync().await;
    assert_eq!(setup.contacts().await, vec![(target.0, "Eve".to_owned())]);
}

#[tokio::test]
async fn a_waiting_edit_goes_along_and_the_copy_is_made_before_the_deletion() {
    let (setup, original) = with_eve().await;
    let source = setup.book("cloud", "Contacts").await;
    let target = setup.book("cloud", "Friends").await;
    setup.cloud.set_unavailable(true);
    let eve = setup.contact("Eve").await;
    setup
        .engine
        .save_contact(source, Some(eve), vcard("eve", "Eve Adams"))
        .await
        .expect("edit offline");
    setup
        .engine
        .move_contact(eve, target)
        .await
        .expect("move offline");
    setup.cloud.set_unavailable(false);
    setup.replay("cloud").await;
    let copy = format!("{}eve.vcf", friends());
    assert!(
        setup
            .cloud
            .data(&copy)
            .expect("copied")
            .contains("FN:Eve Adams")
    );
    assert_eq!(setup.cloud.data(&original), None);
    let requests = setup.cloud.requests();
    let put = requests
        .iter()
        .position(|request| *request == format!("PUT {copy}"));
    let delete = requests
        .iter()
        .position(|request| *request == format!("DELETE {original}"));
    assert!(put.is_some() && put < delete, "{requests:?}");
    assert_eq!(setup.pending().await, 0);
}

#[tokio::test]
async fn a_deletion_refused_after_the_copy_was_saved_leaves_both_copies() {
    let (setup, original) = with_eve().await;
    let target = setup.book("office", "Contacts").await;
    setup
        .engine
        .move_contact(setup.contact("Eve").await, target)
        .await
        .expect("move");
    setup.replay("office").await;
    setup.cloud.set_read_only(&contacts_of("ada"), true);
    setup.replay("cloud").await;
    let conflicts = setup.conflicts().await;
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert!(conflicts[0].deletion);
    assert!(matches!(conflicts[0].problem, DavProblem::Refused(_)));
    assert!(setup.cloud.data(&original).is_some());
    assert!(
        setup
            .office
            .data(&format!("{}eve.vcf", contacts_of("ben")))
            .is_some()
    );
}

#[tokio::test]
async fn an_original_changed_there_after_the_move_waits_for_the_users_choice() {
    let (setup, original) = with_eve().await;
    let source = setup.book("cloud", "Contacts").await;
    let target = setup.book("cloud", "Friends").await;
    setup.cloud.set_unavailable(true);
    setup
        .engine
        .move_contact(setup.contact("Eve").await, target)
        .await
        .expect("move");
    setup.cloud.put(
        &contacts_of("ada"),
        "eve.vcf",
        &vcard("eve", "Eve (theirs)"),
    );
    setup.cloud.set_unavailable(false);
    setup.replay("cloud").await;
    let conflicts = setup.conflicts().await;
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert_eq!(conflicts[0].problem, DavProblem::ChangedThere);
    assert!(conflicts[0].deletion);
    // Take theirs: their changed original stays next to the copy.
    setup
        .engine
        .resolve_dav_conflict(conflicts[0].id, ConflictChoice::TakeTheirs)
        .await
        .expect("take theirs");
    assert_eq!(
        setup.contacts().await,
        vec![
            (source.0, "Eve (theirs)".to_owned()),
            (target.0, "Eve".to_owned())
        ]
    );
    assert!(setup.cloud.data(&original).is_some());
    assert!(setup.cloud.data(&format!("{}eve.vcf", friends())).is_some());
}

#[tokio::test]
async fn a_copy_the_target_refuses_keeps_the_original() {
    let (setup, original) = with_eve().await;
    let source = setup.book("cloud", "Contacts").await;
    let target = setup.book("office", "Contacts").await;
    // Another item with the same UID in the target.
    let earlier = setup
        .office
        .put(&contacts_of("ben"), "eve.vcf", &vcard("eve", "Eve Other"));
    setup
        .engine
        .move_contact(setup.contact("Eve").await, target)
        .await
        .expect("move");
    setup.replay("office").await;
    setup.replay("cloud").await;
    assert!(setup.cloud.data(&original).is_some());
    let conflicts = setup.conflicts().await;
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert!(!conflicts[0].deletion);
    assert!(matches!(conflicts[0].problem, DavProblem::Refused(_)));

    // Take theirs drops the copy: the deletion is dropped too, and the original comes back.
    setup
        .engine
        .resolve_dav_conflict(conflicts[0].id, ConflictChoice::TakeTheirs)
        .await
        .expect("take theirs");
    setup.sync().await;
    assert!(setup.cloud.data(&original).is_some());
    assert!(setup.office.data(&earlier).is_some());
    assert_eq!(
        setup.contacts().await,
        vec![
            (source.0, "Eve".to_owned()),
            (target.0, "Eve Other".to_owned())
        ]
    );
    assert_eq!(setup.pending().await, 0);
}

#[tokio::test]
async fn a_copy_saved_before_its_answer_was_lost_counts_as_saved() {
    let (setup, original) = with_eve().await;
    let target = setup.book("office", "Contacts").await;
    // As after a crash right after the server took the copy: the same card is there already.
    let earlier = setup
        .office
        .put(&contacts_of("ben"), "eve.vcf", &vcard("eve", "Eve"));
    let copy = setup
        .engine
        .move_contact(setup.contact("Eve").await, target)
        .await
        .expect("move");
    setup.replay("office").await;
    setup.replay("cloud").await;
    assert_eq!(setup.conflicts().await, Vec::new());
    assert_eq!(setup.cloud.data(&original), None);
    assert_eq!(
        setup.engine.contact(copy).await.expect("copy").remote_id,
        earlier
    );
    setup.sync().await;
    assert_eq!(setup.contacts().await, vec![(target.0, "Eve".to_owned())]);
    assert_eq!(setup.pending().await, 0);
}

#[tokio::test]
async fn a_copy_the_target_has_synced_already_gives_way_to_it() {
    let (setup, original) = with_eve().await;
    let target = setup.book("office", "Contacts").await;
    let eve = setup.contact("Eve").await;
    // The same card is in the target and synced here before the move.
    setup
        .office
        .put(&contacts_of("ben"), "eve.vcf", &vcard("eve", "Eve"));
    setup.sync().await;
    setup.engine.move_contact(eve, target).await.expect("move");
    setup.replay("office").await;
    setup.replay("cloud").await;
    assert_eq!(setup.conflicts().await, Vec::new());
    assert_eq!(setup.cloud.data(&original), None);
    assert_eq!(setup.pending().await, 0);
    assert_eq!(setup.contacts().await, vec![(target.0, "Eve".to_owned())]);
    // The account's queue goes on: a later change reaches the server.
    let kept = setup.contact("Eve").await;
    let mut card = setup
        .engine
        .contact_details(kept)
        .await
        .expect("details")
        .card;
    card.note = "later".to_owned();
    setup
        .engine
        .update_contact(kept, &card)
        .await
        .expect("saved here");
    setup.replay("office").await;
    assert_eq!(setup.pending().await, 0);
    setup.sync().await;
    assert_eq!(setup.contacts().await, vec![(target.0, "Eve".to_owned())]);
}

#[tokio::test]
async fn keep_mine_on_a_released_deletion_deletes_the_original() {
    let (setup, original) = with_eve().await;
    let target = setup.book("cloud", "Friends").await;
    setup.cloud.set_unavailable(true);
    setup
        .engine
        .move_contact(setup.contact("Eve").await, target)
        .await
        .expect("move");
    setup.cloud.put(
        &contacts_of("ada"),
        "eve.vcf",
        &vcard("eve", "Eve (theirs)"),
    );
    setup.cloud.set_unavailable(false);
    // One replay saves the copy, releases the deletion and parks it as a conflict.
    setup.replay("cloud").await;
    let conflicts = setup.conflicts().await;
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    setup
        .engine
        .resolve_dav_conflict(conflicts[0].id, ConflictChoice::KeepMine)
        .await
        .expect("keep mine");
    setup.replay("cloud").await;
    assert_eq!(setup.cloud.data(&original), None);
    assert!(setup.cloud.data(&format!("{}eve.vcf", friends())).is_some());
    setup.sync().await;
    assert_eq!(setup.contacts().await, vec![(target.0, "Eve".to_owned())]);
    assert_eq!(setup.pending().await, 0);
}

#[tokio::test]
async fn switching_contacts_off_waits_for_a_moves_deletion() {
    let (setup, original) = with_eve().await;
    let target = setup.book("office", "Contacts").await;
    setup.office.set_unavailable(true);
    setup
        .engine
        .move_contact(setup.contact("Eve").await, target)
        .await
        .expect("move");
    let mut off = account("cloud", "ada", &setup.cloud);
    off.contacts = false;
    let refused = setup.engine.update_dav_account(off).await;
    assert!(
        matches!(refused, Err(Error::CollectionHasChanges { .. })),
        "{refused:?}"
    );
    // The settings find the refusal by this.
    let message = refused.map_or_else(|error| error.to_string(), |()| String::new());
    assert!(
        message.contains(hermod_protocol::WAITING_CHANGES),
        "{message}"
    );
    assert_eq!(setup.pending().await, 2);
    // The deletion still goes once the copy is saved.
    setup.office.set_unavailable(false);
    setup.replay("office").await;
    setup.replay("cloud").await;
    assert_eq!(setup.cloud.data(&original), None);
}

#[tokio::test]
async fn switching_contacts_off_sends_their_waiting_changes_first() {
    let (setup, original) = with_eve().await;
    let eve = setup.contact("Eve").await;
    let mut card = setup
        .engine
        .contact_details(eve)
        .await
        .expect("details")
        .card;
    card.note = "sent before".to_owned();
    setup
        .engine
        .update_contact(eve, &card)
        .await
        .expect("saved here");
    let mut off = account("cloud", "ada", &setup.cloud);
    off.contacts = false;
    setup
        .engine
        .update_dav_account(off)
        .await
        .expect("switched off");
    assert_eq!(setup.pending().await, 0);
    let there = setup.cloud.data(&original).unwrap_or_default();
    assert!(there.contains("sent before"), "{there}");
}

#[tokio::test]
async fn switching_off_and_discarding_leaves_a_moved_original_on_the_server() {
    let (setup, original) = with_eve().await;
    let target = setup.book("office", "Contacts").await;
    setup.office.set_unavailable(true);
    setup
        .engine
        .move_contact(setup.contact("Eve").await, target)
        .await
        .expect("move");
    let mut off = account("cloud", "ada", &setup.cloud);
    off.contacts = false;
    setup
        .engine
        .update_dav_account_discarding(off)
        .await
        .expect("switched off");
    // The deletion went; the copy's save still waits for its own server.
    assert_eq!(setup.pending().await, 1);
    setup.office.set_unavailable(false);
    setup.replay("office").await;
    setup.replay("cloud").await;
    assert!(setup.cloud.data(&original).is_some());
    assert!(
        setup
            .office
            .data(&format!("{}eve.vcf", contacts_of("ben")))
            .is_some()
    );
    assert_eq!(setup.contacts().await, vec![(target.0, "Eve".to_owned())]);
    assert_eq!(setup.pending().await, 0);
}

#[tokio::test]
async fn moving_back_before_the_server_saw_the_move_is_a_change_of_the_original() {
    let (setup, original) = with_eve().await;
    let source = setup.book("cloud", "Contacts").await;
    let target = setup.book("office", "Contacts").await;
    setup.cloud.set_unavailable(true);
    setup.office.set_unavailable(true);
    let copy = setup
        .engine
        .move_contact(setup.contact("Eve").await, target)
        .await
        .expect("move");
    setup
        .engine
        .move_contact(copy, source)
        .await
        .expect("move back");
    setup.cloud.set_unavailable(false);
    setup.office.set_unavailable(false);
    setup.replay("office").await;
    setup.replay("cloud").await;
    assert!(setup.cloud.data(&original).is_some());
    assert_eq!(
        setup.office.hrefs(&contacts_of("ben")),
        Vec::<String>::new()
    );
    assert_eq!(setup.contacts().await, vec![(source.0, "Eve".to_owned())]);
    assert_eq!(setup.pending().await, 0);
}

#[tokio::test]
async fn keep_mine_after_a_move_back_keeps_their_changes_to_fields_i_did_not_edit() {
    let card = |email: &str, note: &str| {
        format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:eve\r\nFN:Eve\r\nEMAIL:{email}\r\n\
             NOTE:{note}\r\nEND:VCARD\r\n"
        )
    };
    let setup = Setup::new().await;
    let contacts = contacts_of("ada");
    let href = setup.cloud.put(
        &contacts,
        "eve.vcf",
        &card("eve@example.invalid", "Old note"),
    );
    setup.sync().await;
    let source = setup.book("cloud", "Contacts").await;
    let target = setup.book("office", "Contacts").await;
    setup.cloud.set_unavailable(true);
    setup.office.set_unavailable(true);
    let eve = setup.contact("Eve").await;
    setup
        .engine
        .save_contact(
            source,
            Some(eve),
            card("eve@mine.example.invalid", "Old note"),
        )
        .await
        .expect("edit offline");
    let copy = setup.engine.move_contact(eve, target).await.expect("move");
    setup
        .engine
        .move_contact(copy, source)
        .await
        .expect("move back");
    // Meanwhile they change the note.
    setup.cloud.put(
        &contacts,
        "eve.vcf",
        &card("eve@example.invalid", "Their note"),
    );
    setup.cloud.set_unavailable(false);
    setup.office.set_unavailable(false);
    setup.replay("cloud").await;
    let conflicts = setup.conflicts().await;
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    assert!(conflicts[0].keeps_their_changes);
    setup
        .engine
        .resolve_dav_conflict(conflicts[0].id, ConflictChoice::KeepMine)
        .await
        .expect("keep mine");
    setup.replay("cloud").await;
    let saved = setup.cloud.data(&href).expect("on the server");
    assert!(
        saved.contains("eve@mine.example.invalid") && saved.contains("NOTE:Their note"),
        "{saved}"
    );
    assert_eq!(setup.pending().await, 0);
}

#[tokio::test]
async fn a_copy_moved_on_before_it_was_saved_takes_the_wait_along() {
    let (setup, original) = with_eve().await;
    let office = setup.book("office", "Contacts").await;
    let target = setup.book("cloud", "Friends").await;
    setup.office.set_unavailable(true);
    let copy = setup
        .engine
        .move_contact(setup.contact("Eve").await, office)
        .await
        .expect("move");
    setup
        .engine
        .move_contact(copy, target)
        .await
        .expect("move on");
    // The deletion comes first in the queue and waits; the copy is saved after it.
    setup.replay("cloud").await;
    assert!(setup.cloud.data(&format!("{}eve.vcf", friends())).is_some());
    setup.replay("cloud").await;
    assert_eq!(setup.cloud.data(&original), None);
    assert_eq!(setup.contacts().await, vec![(target.0, "Eve".to_owned())]);
    assert_eq!(setup.pending().await, 0);
}

#[tokio::test]
async fn deleting_the_copy_before_it_was_saved_deletes_the_original() {
    let (setup, original) = with_eve().await;
    let target = setup.book("office", "Contacts").await;
    setup.office.set_unavailable(true);
    let copy = setup
        .engine
        .move_contact(setup.contact("Eve").await, target)
        .await
        .expect("move");
    setup.engine.delete_contact(copy).await.expect("delete");
    setup.replay("cloud").await;
    assert_eq!(setup.cloud.data(&original), None);
    assert_eq!(setup.contacts().await, Vec::new());
    assert_eq!(setup.pending().await, 0);
}

#[tokio::test]
async fn a_repeating_event_moves_as_a_whole_series_to_another_account() {
    let setup = Setup::new().await;
    let personal = setup.cloud.calendar("personal");
    let original = setup.cloud.put(&personal, "series.ics", &series());
    setup.sync().await;
    let target = setup.calendar("office", "Personal").await;
    let events = setup.events().await;
    assert_eq!(events.len(), 1, "{events:?}");
    let copy = setup
        .engine
        .move_event(EventId(events[0].0), target)
        .await
        .expect("move");
    assert_eq!(setup.events().await, vec![(copy.0, target.0)]);
    setup.replay("office").await;
    setup.replay("cloud").await;
    assert_eq!(setup.cloud.data(&original), None);
    let saved = setup.engine.event(copy).await.expect("copy").remote_id;
    let text = setup.office.data(&saved).expect("on the target");
    assert!(
        text.contains("UID:series") && text.contains("RECURRENCE-ID"),
        "{text}"
    );
    assert_eq!(setup.pending().await, 0);
}

/// A series without an ORGANIZER whose changed second occurrence has an attendee.
fn attended_occurrence() -> String {
    let year = year();
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\nUID:club\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART:{year}0501T090000Z\r\nDTEND:{year}0501T100000Z\r\n\
         RRULE:FREQ=WEEKLY;COUNT=3\r\nSUMMARY:Club\r\nEND:VEVENT\r\n\
         BEGIN:VEVENT\r\nUID:club\r\nDTSTAMP:20260101T000000Z\r\n\
         RECURRENCE-ID:{year}0508T090000Z\r\nDTSTART:{year}0508T110000Z\r\n\
         DTEND:{year}0508T120000Z\r\nSUMMARY:Club with a guest\r\n\
         ATTENDEE:mailto:guest@example.invalid\r\nEND:VEVENT\r\n\
         END:VCALENDAR\r\n"
    )
}

#[tokio::test]
async fn attendees_of_one_occurrence_or_without_an_organizer_keep_the_event() {
    let setup = Setup::new().await;
    let personal = setup.cloud.calendar("personal");
    setup
        .cloud
        .put(&personal, "club.ics", &attended_occurrence());
    setup.sync().await;
    let events = setup.events().await;
    assert_eq!(events.len(), 1, "{events:?}");
    let moved = setup
        .engine
        .move_event(EventId(events[0].0), setup.calendar("cloud", "Work").await)
        .await;
    assert!(matches!(moved, Err(Error::DavChange(_))), "{moved:?}");
    assert_eq!(setup.pending().await, 0);
    // Editing and deleting stay as they were: only moving is held back.
    let details = setup
        .engine
        .event_details(EventId(events[0].0), None)
        .await
        .expect("details");
    assert_eq!(details.locked, None);
}

#[tokio::test]
async fn read_only_calendars_and_events_with_attendees_do_not_move() {
    let setup = Setup::new().await;
    let personal = setup.cloud.calendar("personal");
    setup.cloud.put(&personal, "series.ics", &series());
    setup.cloud.put(&personal, "invited.ics", &invitation());
    let work = format!("{ROOT}calendars/ada/work/");
    setup.cloud.set_read_only(&work, true);
    setup.sync().await;
    let (personal_id, work_id) = (
        setup.calendar("cloud", "Personal").await,
        setup.calendar("cloud", "Work").await,
    );
    let mut events = Vec::new();
    for (event, _) in setup.events().await {
        let details = setup
            .engine
            .event_details(EventId(event), None)
            .await
            .expect("details");
        events.push((details.draft.summary, EventId(event)));
    }
    events.sort_by(|left, right| left.0.cmp(&right.0));
    let (planning, review) = (events[0].1, events[1].1);
    let into_read_only = setup.engine.move_event(planning, work_id).await;
    assert!(
        matches!(into_read_only, Err(Error::DavChange(_))),
        "{into_read_only:?}"
    );
    let same = setup.engine.move_event(planning, personal_id).await;
    assert!(matches!(same, Err(Error::DavChange(_))), "{same:?}");
    let invited = setup
        .engine
        .move_event(review, setup.calendar("office", "Personal").await)
        .await;
    assert!(matches!(invited, Err(Error::DavChange(_))), "{invited:?}");
    assert_eq!(setup.pending().await, 0);
    assert_eq!(setup.events().await.len(), 2);
}
