//! The demo's DAV account: a fake CardDAV and CalDAV server on 127.0.0.1 with fictional people
//! at `example.invalid` (a few with full cards, and a read-only company directory) and three
//! calendars around today (with a recurring invitation to answer per occurrence), synced
//! through the real DAV backends. Its password lives in the demo's mock keyring like a real
//! account's in the OS keyring.

use hermod_dav::fake::FakeDavServer;
use hermod_engine::{AccountId, DavAccountConfig, Error};

const USERNAME: &str = "robin";
/// Not a secret: the fake server runs in this process and only knows the demo's data.
const PASSWORD: &str = "demo-app-password";

/// Name and address of each demo contact.
const PEOPLE: [(&str, &str); 10] = [
    ("Amara Okafor", "amara.okafor@larkspur.example.invalid"),
    ("Bastian Lindqvist", "bastian@fjordline.example.invalid"),
    (
        "Chiara Bellandi",
        "chiara.bellandi@studio-ombra.example.invalid",
    ),
    ("Dmitri Volkov", "d.volkov@northwind-labs.example.invalid"),
    ("Élodie Marchand", "elodie@atelier-marchand.example.invalid"),
    ("Farah Haddad", "farah.haddad@larkspur.example.invalid"),
    ("Gustav Brandt", "gustav.brandt@kiel-rowing.example.invalid"),
    ("Hana Sato", "hana.sato@quietpine.example.invalid"),
    ("Ines Duarte", "ines.duarte@larkspur.example.invalid"),
    ("Jonah Whitfield", "jonah@whitfield-bakery.example.invalid"),
];

/// The running fake server and the account that syncs it.
pub(crate) struct DemoDav {
    /// Kept so the server lives as long as the app.
    pub server: FakeDavServer,
    pub account: DavAccountConfig,
}

/// Starts the server with the demo address books and stores the password in the (mock)
/// keyring.
pub(crate) fn start(now: i64) -> Result<DemoDav, Error> {
    let server = tauri::async_runtime::block_on(FakeDavServer::start(USERNAME, PASSWORD));
    let book = format!("/remote.php/dav/addressbooks/users/{USERNAME}/contacts/");
    for (index, (name, email)) in PEOPLE.iter().enumerate() {
        server.put(
            &book,
            &format!("person-{index}.vcf"),
            &vcard(index, name, email),
        );
    }
    // Fuller cards for the contacts editor: phones, an address, a birthday, a note, an inline
    // photo and a property only other apps know (kept when Hermod saves the card).
    server.put(&book, "person-0.vcf", &amara());
    server.put(&book, "person-7.vcf", &hana());
    let directory = server.add_address_book("directory", "Larkspur directory");
    server.put(
        &directory,
        "reception.vcf",
        &vcard(
            PEOPLE.len() + 1,
            "Larkspur reception",
            "reception@larkspur.example.invalid",
        ),
    );
    // Shared by the company: Hermod shows it but refuses changes.
    server.set_read_only(&directory, true);
    let club = server.add_address_book("rowing-club", "Rowing club");
    server.put(
        &club,
        "coach.vcf",
        &vcard(
            PEOPLE.len(),
            "Kirsten Holm",
            "coach@kiel-rowing.example.invalid",
        ),
    );
    add_calendars(&server, now);
    let id = AccountId::new("Cloud").unwrap_or_else(|_| unreachable!("demo ids are not empty"));
    hermod_engine::secrets::save_password(&id, PASSWORD)?;
    let account = DavAccountConfig {
        id,
        url: server.url(),
        username: USERNAME.to_owned(),
        contacts: true,
        calendars: true,
        insecure_plain_loopback: false,
        invitations_by: hermod_engine::InvitationsBy::default(),
        collections: hermod_engine::DavCollections::default(),
    };
    Ok(DemoDav { server, account })
}

/// A small generated avatar (PNG), the demo's inline photo.
const PHOTO: &str = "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\
    lAAAAABJRU5ErkJggg==";

fn amara() -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:urn:uuid:00000000-0000-4000-8000-000000000000\r\n\
         FN:Amara Okafor\r\nN:Okafor;Amara;;;\r\nORG:Larkspur Architects\r\n\
         TITLE:Project lead\r\nEMAIL;TYPE=work:amara.okafor@larkspur.example.invalid\r\n\
         EMAIL;TYPE=home:amara@okafor-home.example.invalid\r\n\
         TEL;TYPE=work:+49 431 555 0142\r\nTEL;TYPE=cell:+49 151 555 0199\r\n\
         ADR;TYPE=work:;;Hafenstraße 12;Kiel;;24103;Germany\r\nBDAY:1988-06-14\r\n\
         NOTE:Leads the Atlas project. Prefers calls before 10.\r\n\
         PHOTO;ENCODING=b;TYPE=PNG:{PHOTO}\r\n\
         X-SOCIALPROFILE;TYPE=mastodon:https://social.example.invalid/@amara\r\nEND:VCARD\r\n"
    )
}

fn hana() -> String {
    "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:urn:uuid:00000000-0000-4000-8000-000000000007\r\n\
     FN:Hana Sato\r\nN:Sato;Hana;;;\r\nORG:Quiet Pine\r\n\
     EMAIL;TYPE=work:hana.sato@quietpine.example.invalid\r\nTEL;TYPE=cell:+81 90 5555 0123\r\n\
     BDAY:--0412\r\nCATEGORIES:Friends,Rowing\r\nEND:VCARD\r\n"
        .to_owned()
}

fn vcard(index: usize, name: &str, email: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:urn:uuid:00000000-0000-4000-8000-{index:012}\r\n\
         FN:{name}\r\nEMAIL;TYPE=work:{email}\r\nEND:VCARD\r\n"
    )
}

/// The local day of the instant `now` (days since 1970-01-01 in the local time zone): the
/// day the UI calls today. The UTC day differs around midnight.
fn local_day(now: i64) -> i64 {
    let offset = jiff::Timestamp::from_second(now).map_or(0, |time| {
        jiff::tz::TimeZone::system().to_offset(time).seconds()
    });
    (now + i64::from(offset)).div_euclid(DAY)
}

/// Floating local time (`YYYYMMDDTHHMMSS`) of `hour:minute` on the day `days` from `now`'s
/// local day.
fn at(now: i64, days: i64, hour: i64, minute: i64) -> String {
    let second = (local_day(now) + days) * DAY + hour * 3_600 + minute * 60;
    format_utc(second, "%Y%m%dT%H%M%S")
}

/// The date (`YYYYMMDD`) of the day `days` from `now`'s local day.
fn date(now: i64, days: i64) -> String {
    format_utc((local_day(now) + days) * DAY, "%Y%m%d")
}

fn format_utc(second: i64, pattern: &str) -> String {
    jiff::Timestamp::from_second(second).map_or_else(
        |_| String::new(),
        |time| {
            time.to_zoned_datetime(jiff::tz::TimeZone::UTC)
                .strftime(pattern)
                .to_string()
        },
    )
}

const DAY: i64 = 86_400;

/// A VEVENT in a VCALENDAR; `extra` holds further properties, one per line.
fn event(uid: &str, summary: &str, times: &str, extra: &str) -> String {
    let extra: String = extra
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .flat_map(|line| [line, "\r\n"])
        .collect();
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Hermod demo//EN\r\nBEGIN:VEVENT\r\n\
         UID:{uid}@hermod-demo.example.invalid\r\nDTSTAMP:20260101T000000Z\r\n\
         SUMMARY:{summary}\r\n{times}{extra}END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

/// Times of an event from `start` to `end` (floating).
fn timed(
    now: i64,
    day: i64,
    (from_hour, from_minute): (i64, i64),
    (to_hour, to_minute): (i64, i64),
) -> String {
    format!(
        "DTSTART:{}\r\nDTEND:{}\r\n",
        at(now, day, from_hour, from_minute),
        at(now, day, to_hour, to_minute)
    )
}

/// All-day dates from `first` for `days` days.
fn all_day(now: i64, first: i64, days: i64) -> String {
    format!(
        "DTSTART;VALUE=DATE:{}\r\nDTEND;VALUE=DATE:{}\r\n",
        date(now, first),
        date(now, first + days)
    )
}

/// The Personal calendar (the fake server's), Work and Rowing club, with single, recurring,
/// tentative, cancelled, all-day and multi-day events around `now`.
#[expect(clippy::too_many_lines, reason = "a list of demo events")]
fn add_calendars(server: &FakeDavServer, now: i64) {
    let personal = server.calendar("personal");
    let work = server.add_calendar("work", "Work", Some("#E9A23B"), &["VEVENT"]);
    let club = server.add_calendar(
        "rowing",
        "Rowing club",
        Some("#2E9E6B"),
        &["VEVENT", "VTODO"],
    );
    let entries = [
        (
            &work,
            "standup",
            event(
                "standup",
                "Team stand-up",
                &timed(now, -30, (9, 30), (9, 45)),
                "RRULE:FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR\nLOCATION:Atlas room",
            ),
        ),
        (
            &work,
            "sync",
            event(
                "atlas-sync",
                "Atlas weekly sync",
                &timed(now, -6, (11, 0), (11, 30)),
                "RRULE:FREQ=WEEKLY;COUNT=12\nLOCATION:Video call\nSEQUENCE:0\n\
                 ORGANIZER;CN=Amara Okafor:mailto:amara.okafor@larkspur.example.invalid\n\
                 ATTENDEE;CN=Amara Okafor;PARTSTAT=ACCEPTED:mailto:amara.okafor@larkspur.example.invalid\n\
                 ATTENDEE;CN=Robin Vale;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:robin@larkspur.example",
            ),
        ),
        (
            &work,
            "review",
            event(
                "review",
                "Atlas design review",
                &timed(now, 1, (14, 0), (15, 30)),
                "LOCATION:Room Fjord, 3rd floor",
            ),
        ),
        (
            &work,
            "harbor",
            event(
                "harbor",
                "Harbor pavilion: contract call",
                &timed(now, 2, (15, 0), (15, 45)),
                "STATUS:TENTATIVE\nLOCATION:Video call",
            ),
        ),
        (
            &work,
            "vendor",
            event(
                "vendor",
                "Facade vendor demo",
                &timed(now, 0, (16, 0), (17, 0)),
                "STATUS:CANCELLED",
            ),
        ),
        (
            &work,
            "site",
            event(
                "site",
                "Site visit, north wing",
                &timed(now, 3, (8, 0), (11, 0)),
                "LOCATION:Atlas site, gate 2",
            ),
        ),
        (
            &work,
            "offsite",
            event(
                "offsite",
                "Studio offsite",
                &all_day(now, 8, 2),
                "LOCATION:Fjordline lodge",
            ),
        ),
        (
            &personal,
            "dentist",
            event("dentist", "Dentist", &timed(now, 4, (8, 15), (9, 0)), ""),
        ),
        (
            &personal,
            "birthday",
            event(
                "birthday",
                "Hana's birthday",
                &all_day(now, 5, 1),
                "RRULE:FREQ=YEARLY",
            ),
        ),
        (
            &personal,
            "kiel",
            event(
                "kiel",
                "Weekend in Kiel",
                &all_day(now, 11, 3),
                "LOCATION:Kiel",
            ),
        ),
        (
            &personal,
            "dinner",
            event(
                "dinner",
                "Dinner with Jonah",
                &timed(now, 2, (19, 30), (22, 0)),
                "LOCATION:Whitfield Bakery & Bistro",
            ),
        ),
        (
            &club,
            "training",
            event(
                "training",
                "Rowing training",
                &timed(now, -21, (18, 0), (19, 30)),
                "RRULE:FREQ=WEEKLY;BYDAY=TU,TH\nLOCATION:Kiel boathouse",
            ),
        ),
        (
            &club,
            "regatta",
            event(
                "regatta",
                "Spring regatta",
                &all_day(now, 13, 1),
                "LOCATION:Kiel harbour",
            ),
        ),
    ];
    for (calendar, name, data) in entries {
        server.put(calendar, &format!("{name}.ics"), &data);
    }
}

/// The calendar of the demo invitation: Amara invites Robin's work address to a presentation
/// tomorrow that overlaps the design review.
pub(crate) fn invitation(now: i64, attendee: &str) -> String {
    let times = timed(now, 1, (15, 0), (16, 0));
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Larkspur//Calendar//EN\r\nMETHOD:REQUEST\r\n\
         BEGIN:VEVENT\r\nUID:atlas-presentation@larkspur.example.invalid\r\nSEQUENCE:0\r\n\
         DTSTAMP:20260101T000000Z\r\nSUMMARY:Atlas: client presentation\r\n{times}\
         LOCATION:Larkspur office, room Harbor\r\n\
         ORGANIZER;CN=Amara Okafor:mailto:amara.okafor@larkspur.example.invalid\r\n\
         ATTENDEE;CN=Amara Okafor;PARTSTAT=ACCEPTED:mailto:amara.okafor@larkspur.example.invalid\r\n\
         ATTENDEE;CN=Robin Vale;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{attendee}\r\n\
         ATTENDEE;CN=Ines Duarte;PARTSTAT=TENTATIVE:mailto:ines.duarte@larkspur.example.invalid\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}
