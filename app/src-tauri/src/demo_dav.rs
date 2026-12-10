//! The demo's DAV account: a fake CardDAV and CalDAV server on 127.0.0.1 with fictional people
//! at `example.invalid` and three calendars around today, synced through the real DAV backends. Its password lives in the demo's
//! mock keyring like a real account's in the OS keyring.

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
    };
    Ok(DemoDav { server, account })
}

fn vcard(index: usize, name: &str, email: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:urn:uuid:00000000-0000-4000-8000-{index:012}\r\n\
         FN:{name}\r\nEMAIL;TYPE=work:{email}\r\nEND:VCARD\r\n"
    )
}

/// Floating local time (`YYYYMMDDTHHMMSS`) of `hour:minute` on the day `days` from `now`'s day.
fn at(now: i64, days: i64, hour: i64, minute: i64) -> String {
    let second = (now.div_euclid(DAY) + days) * DAY + hour * 3_600 + minute * 60;
    format_utc(second, "%Y%m%dT%H%M%S")
}

/// The date (`YYYYMMDD`) of the day `days` from `now`'s day.
fn date(now: i64, days: i64) -> String {
    format_utc((now.div_euclid(DAY) + days) * DAY, "%Y%m%d")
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
