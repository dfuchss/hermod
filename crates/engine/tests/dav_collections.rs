//! The user's choice of address books and calendars against the in-process fake DAV server:
//! every collection the server lists is synced until switched off; one switched off loses its
//! contacts or events here (search and recipient suggestions too) but stays listed, and comes
//! back afresh when switched on; changes that have not reached the server keep it from being
//! switched off; the defaults for new contacts and events count only while synced and
//! writable, one of each kind; the choices are kept in the accounts file by URL.

use chrono::Datelike;
use hermod_engine::fake::{FakeConnector, FakeDavServer, FakeServer, QRESYNC};
use hermod_engine::{
    AccountId, AgendaItem, AgendaQuery, CalendarId, CalendarOverride, Config, DavAccountConfig,
    DavCollection, DavCollectionKind, DavCollections, Engine, EngineSettings, Error,
    PasswordSource, collection_key,
};
use hermod_protocol::{SettingsChange, SettingsImport};
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

struct Password;

impl PasswordSource for Password {
    fn password(&self, _account: &AccountId) -> Result<String, Error> {
        Ok("secret".to_owned())
    }

    fn rejected(&self, _account: &AccountId, _password: &str) {}
}

fn cloud() -> AccountId {
    AccountId::new("cloud").expect("account id")
}

fn vcard(uid: &str, name: &str, email: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\nEMAIL:{email}\r\nEND:VCARD\r\n"
    )
}

/// Next year: inside the expansion window whenever the test runs.
fn year() -> i32 {
    chrono::Utc::now().year() + 1
}

/// An event on 2 June next year, 10:00 to 11:00 UTC.
fn event(uid: &str, summary: &str) -> String {
    let year = year();
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
         DTSTAMP:20260101T000000Z\r\nDTSTART:{year}0602T100000Z\r\nDTEND:{year}0602T110000Z\r\n\
         SUMMARY:{summary}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn account(id: AccountId, url: String) -> DavAccountConfig {
    DavAccountConfig {
        id,
        url,
        username: "ada".to_owned(),
        contacts: true,
        calendars: true,
        insecure_plain_loopback: false,
        invitations_by: hermod_engine::InvitationsBy::default(),
        collections: DavCollections::default(),
    }
}

struct Setup {
    directory: TempDir,
    dav: FakeDavServer,
    /// The address book `club` ("Rowing club") with the coach.
    club: String,
    /// The calendar `holidays` ("Holidays") with one event.
    holidays: String,
    /// The read-only calendar `team` ("Team").
    team: String,
    engine: Engine<FakeConnector>,
}

impl Setup {
    /// A DAV account `cloud` (and `extra` accounts on the same server) in an accounts file.
    async fn new(extra: &[&str]) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let dav = FakeDavServer::start("ada", "secret").await;
        let club = dav.add_address_book("club", "Rowing club");
        dav.put(
            &club,
            "coach.vcf",
            &vcard("urn:uuid:coach", "Kirsten Holm", "coach@club.example"),
        );
        let holidays = dav.add_calendar("holidays", "Holidays", None, &["VEVENT"]);
        dav.put(&holidays, "summer.ics", &event("summer", "Summer fair"));
        let team = dav.add_calendar("team", "Team", None, &["VEVENT"]);
        dav.set_read_only(&team, true);
        let mut config = Config::default();
        config.dav.push(account(cloud(), dav.url()));
        for id in extra {
            config
                .dav
                .push(account(AccountId::new(*id).expect("id"), dav.url()));
        }
        let file = directory.path().join("accounts.toml");
        config.save(&file).expect("accounts file");
        let mail = FakeServer::new(QRESYNC);
        mail.set_dav_passwords(Arc::new(Password));
        let engine = Engine::from_config_file(
            &directory.path().join("data"),
            &file,
            FakeConnector(mail),
            EngineSettings::default(),
        )
        .expect("open engine");
        Self {
            directory,
            dav,
            club,
            holidays,
            team,
            engine,
        }
    }

    fn file(&self) -> PathBuf {
        self.directory.path().join("accounts.toml")
    }

    /// The choices as the accounts file has them.
    fn saved(&self, id: &AccountId) -> DavCollections {
        Config::load(&self.file())
            .expect("accounts file")
            .dav_account(id)
            .expect("account")
            .collections
            .clone()
    }

    async fn sync(&self, id: &AccountId) {
        self.engine.sync_dav(id).await.expect("sync");
    }

    async fn collections(&self, id: &AccountId) -> Vec<DavCollection> {
        self.engine
            .dav_accounts()
            .await
            .expect("accounts")
            .into_iter()
            .find(|account| account.id == id.to_string())
            .expect("account")
            .collections
    }

    async fn collection(&self, href: &str) -> DavCollection {
        self.collections(&cloud())
            .await
            .into_iter()
            .find(|collection| collection.href == href)
            .expect("listed")
    }

    async fn book_names(&self) -> Vec<String> {
        let accounts = self.engine.dav_accounts().await.expect("accounts");
        accounts[0]
            .address_books
            .iter()
            .map(|book| book.name.clone())
            .collect()
    }

    async fn calendar_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .engine
            .calendars()
            .await
            .expect("calendars")
            .into_iter()
            .filter(|calendar| calendar.account == "cloud")
            .map(|calendar| calendar.name)
            .collect();
        names.sort();
        names
    }

    async fn calendar_id(&self, name: &str) -> CalendarId {
        let calendars = self.engine.calendars().await.expect("calendars");
        let found = calendars
            .iter()
            .find(|calendar| calendar.name == name && calendar.account == "cloud")
            .expect("calendar");
        CalendarId(found.id)
    }

    /// What the agenda has in June next year.
    async fn june(&self) -> Vec<String> {
        self.june_items()
            .await
            .into_iter()
            .filter_map(|item| item.summary)
            .collect()
    }

    /// The agenda's occurrences in June next year.
    async fn june_items(&self) -> Vec<AgendaItem> {
        let start = chrono::NaiveDate::from_ymd_opt(year(), 6, 1)
            .expect("date")
            .and_hms_opt(0, 0, 0)
            .expect("time")
            .and_utc()
            .timestamp();
        let end = start + 30 * 86_400;
        self.engine
            .agenda(AgendaQuery {
                start,
                end,
                local_start: start,
                local_end: end,
            })
            .await
            .expect("agenda")
    }

    async fn coach_is_known(&self) -> [bool; 3] {
        let searched = self
            .engine
            .search_contacts("kirsten", 10)
            .await
            .expect("search");
        let suggested = self
            .engine
            .recipient_suggestions("coach", 10)
            .await
            .expect("suggestions");
        let listed = self.engine.contact_list().await.expect("list");
        [
            !searched.is_empty(),
            suggested
                .iter()
                .any(|suggestion| suggestion.email == "coach@club.example"),
            listed
                .iter()
                .any(|entry| entry.name.as_deref() == Some("Kirsten Holm")),
        ]
    }

    /// The calendars marked as the default: (account, name).
    async fn default_calendars(&self) -> Vec<(String, String)> {
        self.engine
            .calendars()
            .await
            .expect("calendars")
            .into_iter()
            .filter(|calendar| calendar.default)
            .map(|calendar| (calendar.account, calendar.name))
            .collect()
    }

    async fn switch(&self, kind: DavCollectionKind, href: &str, on: bool) -> Result<(), Error> {
        self.engine
            .set_collection_sync(&cloud(), kind, href, on)
            .await
    }
}

#[tokio::test]
async fn every_listed_collection_is_synced_until_switched_off() {
    let setup = Setup::new(&[]).await;
    setup.sync(&cloud()).await;
    let collections = setup.collections(&cloud()).await;
    let mut listed: Vec<(DavCollectionKind, &str, bool, bool)> = collections
        .iter()
        .map(|collection| {
            (
                collection.kind,
                collection.name.as_str(),
                collection.synced,
                collection.default,
            )
        })
        .collect();
    listed.sort_by(|a, b| a.1.cmp(b.1));
    assert_eq!(
        listed,
        [
            (DavCollectionKind::AddressBook, "Contacts", true, false),
            (DavCollectionKind::Calendar, "Holidays", true, false),
            (DavCollectionKind::Calendar, "Personal", true, false),
            (DavCollectionKind::AddressBook, "Rowing club", true, false),
            (DavCollectionKind::Calendar, "Team", true, false),
        ]
    );
    assert!(setup.collection(&setup.team).await.read_only);
    assert_eq!(setup.coach_is_known().await, [true; 3]);
    assert_eq!(setup.june().await, ["Summer fair"]);
    // Nothing chosen: nothing written.
    assert_eq!(setup.saved(&cloud()), DavCollections::default());
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn an_address_book_switched_off_leaves_contacts_search_and_suggestions() {
    let setup = Setup::new(&[]).await;
    setup.sync(&cloud()).await;
    let kind = DavCollectionKind::AddressBook;

    setup.switch(kind, &setup.club, false).await.expect("off");
    assert_eq!(setup.coach_is_known().await, [false; 3]);
    assert_eq!(setup.book_names().await, ["Contacts"]);
    // Still listed, to be switched on again; the choice is in the file by URL.
    let club = setup.collection(&setup.club).await;
    assert!(!club.synced);
    assert_eq!(club.name, "Rowing club");
    assert_eq!(
        setup.saved(&cloud()).unsynced_address_books,
        [collection_key(&setup.club)]
    );

    // A sync leaves it alone.
    setup.sync(&cloud()).await;
    assert_eq!(setup.coach_is_known().await, [false; 3]);
    assert!(!setup.collection(&setup.club).await.synced);

    // On again: synced afresh, with what the server has now.
    setup.dav.put(
        &setup.club,
        "captain.vcf",
        &vcard("urn:uuid:captain", "Lars Berg", "captain@club.example"),
    );
    setup.switch(kind, &setup.club, true).await.expect("on");
    setup.sync(&cloud()).await;
    assert_eq!(setup.coach_is_known().await, [true; 3]);
    let found = setup
        .engine
        .search_contacts("lars", 10)
        .await
        .expect("search");
    assert_eq!(found.len(), 1);
    assert!(setup.collection(&setup.club).await.synced);
    assert_eq!(setup.saved(&cloud()), DavCollections::default());
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_calendar_switched_off_leaves_the_agenda_and_the_calendar_list() {
    let setup = Setup::new(&[]).await;
    setup.sync(&cloud()).await;
    let kind = DavCollectionKind::Calendar;
    assert_eq!(
        setup.calendar_names().await,
        ["Holidays", "Personal", "Team"]
    );

    setup
        .switch(kind, &setup.holidays, false)
        .await
        .expect("off");
    assert_eq!(setup.calendar_names().await, ["Personal", "Team"]);
    assert_eq!(setup.june().await, Vec::<String>::new());
    setup.sync(&cloud()).await;
    assert_eq!(setup.calendar_names().await, ["Personal", "Team"]);
    assert_eq!(
        setup.saved(&cloud()).unsynced_calendars,
        [collection_key(&setup.holidays)]
    );

    // Switched on and synced again after the engine starts anew from the accounts file.
    let Setup {
        directory,
        dav,
        club,
        holidays,
        team,
        engine,
    } = setup;
    engine.shutdown().await;
    drop(engine);
    let mail = FakeServer::new(QRESYNC);
    mail.set_dav_passwords(Arc::new(Password));
    let engine = Engine::from_config_file(
        &directory.path().join("data"),
        &directory.path().join("accounts.toml"),
        FakeConnector(mail),
        EngineSettings::default(),
    )
    .expect("open engine");
    let setup = Setup {
        directory,
        dav,
        club,
        holidays,
        team,
        engine,
    };
    assert!(!setup.collection(&setup.holidays).await.synced);
    setup.switch(kind, &setup.holidays, true).await.expect("on");
    setup.sync(&cloud()).await;
    assert_eq!(
        setup.calendar_names().await,
        ["Holidays", "Personal", "Team"]
    );
    assert_eq!(setup.june().await, ["Summer fair"]);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn changes_that_have_not_reached_the_server_keep_a_collection_on() {
    let setup = Setup::new(&[]).await;
    setup.sync(&cloud()).await;
    let calendar = setup.calendar_id("Holidays").await;
    setup.dav.set_unavailable(true);
    setup
        .engine
        .save_event(calendar, None, event("offline", "Boat race"))
        .await
        .expect("saved here while offline");

    let refused = setup
        .switch(DavCollectionKind::Calendar, &setup.holidays, false)
        .await;
    assert!(
        matches!(&refused, Err(Error::CollectionHasChanges { name, .. }) if name.contains("Holidays")),
        "{refused:?}"
    );
    let message = refused.map_err(|error| error.to_string()).unwrap_err();
    assert!(message.contains("not reached the server"), "{message}");
    // Nothing changed: the change still waits, the calendar is still synced.
    let mut june = setup.june().await;
    june.sort();
    assert_eq!(june, ["Boat race", "Summer fair"]);
    assert!(setup.collection(&setup.holidays).await.synced);
    assert_eq!(setup.saved(&cloud()), DavCollections::default());
    assert_eq!(
        setup.engine.pending_dav_changes().await.expect("pending"),
        [(cloud(), 1)]
    );

    // With the server back, the change goes out first, then the calendar is switched off.
    setup.dav.set_unavailable(false);
    setup
        .switch(DavCollectionKind::Calendar, &setup.holidays, false)
        .await
        .expect("off");
    assert_eq!(setup.june().await, Vec::<String>::new());
    let on_server = setup.dav.hrefs(&setup.holidays);
    assert_eq!(on_server.len(), 2, "{on_server:?}");
    assert_eq!(
        setup.engine.pending_dav_changes().await.expect("pending"),
        []
    );
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn only_a_synced_writable_collection_can_be_the_default() {
    let setup = Setup::new(&[]).await;
    setup.sync(&cloud()).await;
    let kind = DavCollectionKind::Calendar;
    assert_eq!(setup.default_calendars().await, []);

    setup
        .engine
        .set_default_collection(&cloud(), kind, Some(&setup.holidays))
        .await
        .expect("default");
    assert_eq!(
        setup.default_calendars().await,
        [("cloud".to_owned(), "Holidays".to_owned())]
    );
    assert!(setup.collection(&setup.holidays).await.default);
    assert_eq!(
        setup.saved(&cloud()).default_calendar.as_deref(),
        Some(collection_key(&setup.holidays).as_str())
    );

    let read_only = setup
        .engine
        .set_default_collection(&cloud(), kind, Some(&setup.team))
        .await;
    assert!(
        matches!(&read_only, Err(Error::NoDefault(reason)) if reason.contains("read-only")),
        "{read_only:?}"
    );
    let personal = setup.dav.calendar("personal");
    setup.switch(kind, &personal, false).await.expect("off");
    let off = setup
        .engine
        .set_default_collection(&cloud(), kind, Some(&personal))
        .await;
    assert!(
        matches!(&off, Err(Error::NoDefault(reason)) if reason.contains("not synced")),
        "{off:?}"
    );
    let unknown = setup
        .engine
        .set_default_collection(&cloud(), kind, Some("/nowhere/"))
        .await;
    assert!(
        matches!(unknown, Err(Error::UnknownCollection { .. })),
        "{unknown:?}"
    );
    assert!(setup.collection(&setup.holidays).await.default, "unchanged");

    // The address book default is apart.
    setup
        .engine
        .set_default_collection(&cloud(), DavCollectionKind::AddressBook, Some(&setup.club))
        .await
        .expect("default book");
    let accounts = setup.engine.dav_accounts().await.expect("accounts");
    let books: Vec<(&str, bool)> = accounts[0]
        .address_books
        .iter()
        .map(|book| (book.name.as_str(), book.default))
        .collect();
    assert_eq!(books, [("Contacts", false), ("Rowing club", true)]);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn there_is_one_default_and_none_once_it_is_off_or_gone() {
    let other = AccountId::new("other").expect("id");
    let setup = Setup::new(&["other"]).await;
    setup.sync(&cloud()).await;
    setup.sync(&other).await;
    let kind = DavCollectionKind::Calendar;
    setup
        .engine
        .set_default_collection(&cloud(), kind, Some(&setup.holidays))
        .await
        .expect("default");

    // Choosing another account's calendar clears this one's.
    setup
        .engine
        .set_default_collection(&other, kind, Some(&setup.holidays))
        .await
        .expect("default");
    assert_eq!(
        setup.default_calendars().await,
        [("other".to_owned(), "Holidays".to_owned())]
    );
    assert_eq!(setup.saved(&cloud()).default_calendar, None);
    assert_eq!(
        setup.saved(&other).default_calendar.as_deref(),
        Some(collection_key(&setup.holidays).as_str())
    );

    // Switched off, it is no default (the UI takes the first writable calendar); on again,
    // it is the default again.
    let switch = |on| {
        setup
            .engine
            .set_collection_sync(&other, kind, &setup.holidays, on)
    };
    switch(false).await.expect("off");
    assert_eq!(setup.default_calendars().await, []);
    assert!(
        !setup
            .collections(&other)
            .await
            .iter()
            .any(|collection| collection.default)
    );
    switch(true).await.expect("on");
    setup.sync(&other).await;
    assert_eq!(
        setup.default_calendars().await,
        [("other".to_owned(), "Holidays".to_owned())]
    );

    // Gone on the server: no default, nothing fails.
    setup.dav.remove_collection(&setup.holidays);
    setup.sync(&other).await;
    assert_eq!(setup.default_calendars().await, []);
    setup
        .engine
        .set_default_collection(&other, kind, None)
        .await
        .expect("no default");
    assert_eq!(setup.saved(&other), DavCollections::default());
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn an_unknown_collection_cannot_be_switched() {
    let setup = Setup::new(&[]).await;
    // Before the first sync nothing is listed.
    let early = setup
        .switch(DavCollectionKind::AddressBook, &setup.club, false)
        .await;
    assert!(
        matches!(early, Err(Error::UnknownCollection { .. })),
        "{early:?}"
    );
    setup.sync(&cloud()).await;
    // An address book is no calendar.
    let wrong_kind = setup
        .switch(DavCollectionKind::Calendar, &setup.club, false)
        .await;
    assert!(
        matches!(wrong_kind, Err(Error::UnknownCollection { .. })),
        "{wrong_kind:?}"
    );
    // Switching what is already so changes nothing.
    setup
        .switch(DavCollectionKind::AddressBook, &setup.club, true)
        .await
        .expect("already on");
    assert_eq!(setup.saved(&cloud()), DavCollections::default());
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn an_account_edit_keeps_the_choices_unless_it_is_another_server() {
    let setup = Setup::new(&[]).await;
    setup.sync(&cloud()).await;
    setup
        .switch(DavCollectionKind::AddressBook, &setup.club, false)
        .await
        .expect("off");
    setup
        .engine
        .set_default_collection(&cloud(), DavCollectionKind::Calendar, Some(&setup.holidays))
        .await
        .expect("default");
    let chosen = setup.saved(&cloud());

    // The form has no choices: they stay as the engine has them.
    let mut edited = account(cloud(), setup.dav.url());
    edited.calendars = false;
    setup
        .engine
        .update_dav_account(edited.clone())
        .await
        .expect("update");
    assert_eq!(setup.saved(&cloud()), chosen);
    edited.calendars = true;
    // Another path on the same server is the same account.
    edited.url = format!("{}/dav/", setup.dav.url().trim_end_matches('/'));
    setup
        .engine
        .update_dav_account(edited.clone())
        .await
        .expect("update");
    assert_eq!(setup.saved(&cloud()), chosen);

    // Another user has other collections.
    edited.username = "grace".to_owned();
    setup
        .engine
        .update_dav_account(edited)
        .await
        .expect("update");
    assert_eq!(setup.saved(&cloud()), DavCollections::default());
    setup.engine.shutdown().await;
}

/// A DAV account no test reaches (nothing listens on port 9), with `choices`.
fn unreachable(id: &str, choices: DavCollections) -> DavAccountConfig {
    DavAccountConfig {
        collections: choices,
        ..account(
            AccountId::new(id).expect("id"),
            "https://127.0.0.1:9/".to_owned(),
        )
    }
}

/// Imports the DAV account `account` from a settings file.
async fn import(
    engine: &Engine<FakeConnector>,
    account: DavAccountConfig,
) -> hermod_protocol::SettingsImported {
    let choice = SettingsImport {
        token: 0,
        accounts: vec![account.id.to_string()],
        signatures: false,
        preferences: false,
    };
    let mut config = Config::default();
    config.dav.push(account);
    engine
        .import_settings(config, &choice)
        .await
        .expect("import")
}

#[tokio::test]
async fn an_account_added_or_imported_with_a_default_takes_it_over() {
    let setup = Setup::new(&[]).await;
    setup.sync(&cloud()).await;
    let engine = &setup.engine;
    engine
        .set_default_collection(&cloud(), DavCollectionKind::Calendar, Some(&setup.holidays))
        .await
        .expect("default");
    engine
        .set_default_collection(&cloud(), DavCollectionKind::AddressBook, Some(&setup.club))
        .await
        .expect("default");

    // Added with a default calendar: the other account's is cleared, its address book stays.
    let calendar = DavCollections {
        default_calendar: Some("/calendars/ada/work/".to_owned()),
        ..DavCollections::default()
    };
    engine
        .add_dav_account(unreachable("third", calendar))
        .await
        .expect("add");
    let cloud_choices = setup.saved(&cloud());
    assert_eq!(cloud_choices.default_calendar, None);
    assert_eq!(
        cloud_choices.default_address_book,
        Some(collection_key(&setup.club))
    );
    let third = AccountId::new("third").expect("id");
    assert_eq!(
        setup.saved(&third).default_calendar.as_deref(),
        Some("/calendars/ada/work")
    );

    // Imported: a new account and an update, each with a default address book.
    let book = |href: &str| DavCollections {
        default_address_book: Some(href.to_owned()),
        ..DavCollections::default()
    };
    let imported = import(engine, unreachable("fourth", book("/books/ada/family/"))).await;
    assert_eq!(imported.created, ["fourth"]);
    assert_eq!(setup.saved(&cloud()), DavCollections::default());
    let fourth = AccountId::new("fourth").expect("id");
    assert_eq!(setup.saved(&fourth), book("/books/ada/family"));

    let imported = import(engine, unreachable("third", book("/books/ada/friends/"))).await;
    assert_eq!(imported.updated, ["third"]);
    assert_eq!(setup.saved(&third), book("/books/ada/friends"));
    assert_eq!(setup.saved(&fourth), DavCollections::default());
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn an_import_with_other_spellings_of_the_same_choices_changes_nothing() {
    let setup = Setup::new(&[]).await;
    let choices = |href: &str| DavCollections {
        unsynced_calendars: vec![href.to_owned()],
        ..DavCollections::default()
    };
    setup
        .engine
        .add_dav_account(unreachable("third", choices("/calendars/ada/%7Eteam")))
        .await
        .expect("add");
    let mut file = Config::default();
    file.dav.push(unreachable(
        "third",
        choices("https://127.0.0.1:9/calendars/ada/~team/"),
    ));
    let path = setup.directory.path().join("import.toml");
    file.save(&path).expect("save");
    let text = std::fs::read_to_string(&path).expect("read");
    let (_, preview) = setup.engine.preview_settings(&text).expect("preview");
    assert_eq!(preview.accounts[0].change, SettingsChange::Unchanged);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn clearing_a_default_kind_clears_it_on_every_account() {
    let other = AccountId::new("other").expect("id");
    let setup = Setup::new(&["other"]).await;
    setup.sync(&cloud()).await;
    setup.sync(&other).await;
    let engine = &setup.engine;
    engine
        .set_default_collection(&other, DavCollectionKind::Calendar, Some(&setup.holidays))
        .await
        .expect("default");
    engine
        .set_default_collection(&cloud(), DavCollectionKind::AddressBook, Some(&setup.club))
        .await
        .expect("default");
    engine
        .clear_default(DavCollectionKind::Calendar)
        .await
        .expect("clear");
    assert_eq!(setup.saved(&other), DavCollections::default());
    assert_eq!(
        setup.saved(&cloud()).default_address_book,
        Some(collection_key(&setup.club))
    );
    setup.engine.shutdown().await;
}

/// The user's own settings of Holidays: read-only in Hermod, named Fairs, dark red.
fn fairs() -> CalendarOverride {
    CalendarOverride {
        read_only: true,
        color: Some("#AA0000".to_owned()),
        name: Some(" Fairs ".to_owned()),
    }
}

#[tokio::test]
async fn a_calendar_read_only_in_hermod_takes_nothing_new_and_is_no_default() {
    let setup = Setup::new(&[]).await;
    setup.sync(&cloud()).await;
    let kind = DavCollectionKind::Calendar;
    setup
        .engine
        .set_default_collection(&cloud(), kind, Some(&setup.holidays))
        .await
        .expect("default");
    setup
        .engine
        .set_calendar_override(&cloud(), &setup.holidays, fairs())
        .await
        .expect("settings");

    // Made read-only, it is no longer the default: cleared in the same save.
    let saved = setup.saved(&cloud());
    assert_eq!(saved.default_calendar, None);
    assert_eq!(
        saved.calendar_override(&setup.holidays),
        CalendarOverride {
            read_only: true,
            color: Some("#aa0000".to_owned()),
            name: Some("Fairs".to_owned()),
        }
    );
    assert_eq!(setup.default_calendars().await, []);
    let shown = setup.collection(&setup.holidays).await;
    assert_eq!(
        (shown.name.as_str(), shown.read_only, shown.default),
        ("Fairs", true, false)
    );
    assert_eq!(
        (shown.server_name.as_str(), shown.server_read_only),
        ("Holidays", false)
    );

    let holidays = setup.calendar_id("Fairs").await;
    let saving = setup
        .engine
        .save_event(holidays, None, event("winter", "Winter fair"))
        .await;
    assert!(
        matches!(&saving, Err(Error::DavChange(reason)) if reason.contains("read-only in Hermod")),
        "{saving:?}"
    );
    let default = setup
        .engine
        .set_default_collection(&cloud(), kind, Some(&setup.holidays))
        .await;
    assert!(
        matches!(&default, Err(Error::NoDefault(reason)) if reason.contains("read-only")),
        "{default:?}"
    );
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn the_users_name_and_colour_are_shown_and_a_sync_keeps_them() {
    let setup = Setup::new(&[]).await;
    setup.sync(&cloud()).await;
    setup
        .engine
        .set_calendar_override(&cloud(), &setup.holidays, fairs())
        .await
        .expect("settings");
    // A sync takes the server's name and colour into the store; the user's stay on top.
    setup.sync(&cloud()).await;
    assert_eq!(setup.calendar_names().await, ["Fairs", "Personal", "Team"]);
    let items = setup.june_items().await;
    let shown: Vec<(&str, Option<&str>)> = items
        .iter()
        .map(|item| (item.calendar_name.as_str(), item.color.as_deref()))
        .collect();
    assert_eq!(shown, [("Fairs", Some("#aa0000"))]);

    // Cleared: as the server has it, writable again, and nothing is left in the file.
    setup
        .engine
        .set_calendar_override(&cloud(), &setup.holidays, CalendarOverride::default())
        .await
        .expect("cleared");
    assert_eq!(setup.saved(&cloud()), DavCollections::default());
    let back = setup.collection(&setup.holidays).await;
    assert_eq!((back.name.as_str(), back.read_only), ("Holidays", false));

    let invalid = setup
        .engine
        .set_calendar_override(
            &cloud(),
            &setup.holidays,
            CalendarOverride {
                color: Some("red".to_owned()),
                ..CalendarOverride::default()
            },
        )
        .await;
    assert!(
        matches!(invalid, Err(Error::InvalidSettings(_))),
        "{invalid:?}"
    );
    setup.engine.shutdown().await;
}
