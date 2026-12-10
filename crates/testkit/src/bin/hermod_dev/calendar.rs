//! Contacts and calendars: vCards and events stored with DAV PUT (MKCALENDAR for new
//! calendars) by `curl` inside the server's container, as another client would.

use crate::Result;
use crate::settings::{Settings, address};
use jiff::{SignedDuration, Timestamp, ToSpan, tz::TimeZone};
use std::fmt::Write as _;
use std::io::Write;
use std::process::{Command, Stdio};

/// A DAV server reached from inside its container.
struct Dav<'a> {
    container: &'a str,
    port: u16,
    user: &'a str,
    password: &'a str,
}

impl Dav<'_> {
    /// Sends `body` with `method` to `path`; fails unless the status is `expected`.
    fn send(&self, method: &str, path: &str, content_type: &str, body: &str) -> Result<()> {
        let url = format!("http://localhost:{}{path}", self.port);
        let login = format!("{}:{}", self.user, self.password);
        let header = format!("Content-Type: {content_type}");
        let mut child = Command::new("docker")
            .args([
                "exec",
                "-i",
                self.container,
                "curl",
                "-s",
                "-o",
                "/dev/null",
            ])
            .args([
                "-w",
                "%{http_code}",
                "-u",
                &login,
                "-X",
                method,
                "-H",
                &header,
            ])
            .args(["-H", "Depth: 1"])
            .args(["--data-binary", "@-", &url])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .ok_or("no stdin")?
            .write_all(body.as_bytes())?;
        let output = child.wait_with_output()?;
        let status = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if matches!(status.as_str(), "200" | "201" | "204" | "207") {
            Ok(())
        } else {
            Err(format!("{method} {path} on {}: HTTP {status}", self.container).into())
        }
    }

    fn put(&self, path: &str, content_type: &str, body: &str) -> Result<()> {
        self.send("PUT", path, content_type, body)
    }

    fn make_calendar(&self, path: &str, name: &str, color: &str) -> Result<()> {
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<C:mkcalendar xmlns=\"DAV:\" \
             xmlns:C=\"urn:ietf:params:xml:ns:caldav\" xmlns:A=\"http://apple.com/ns/ical/\">\
             <set><prop><displayname>{name}</displayname><A:calendar-color>{color}\
             </A:calendar-color></prop></set></C:mkcalendar>"
        );
        self.send("MKCALENDAR", path, "application/xml", &body)
    }
}

/// `20261210T100000Z`.
fn utc(at: Timestamp) -> String {
    at.strftime("%Y%m%dT%H%M%SZ").to_string()
}

/// `20261210`.
fn day(at: Timestamp) -> String {
    at.strftime("%Y%m%d").to_string()
}

/// Today at `hour`:00 UTC plus `days`.
pub(crate) fn at(days: i64, hour: i8) -> Result<Timestamp> {
    let today = TimeZone::UTC.to_datetime(Timestamp::now()).date();
    let date = today.checked_add(days.days())?;
    Ok(TimeZone::UTC.to_timestamp(date.at(hour, 0, 0, 0))?)
}

/// What makes an event.
pub(crate) struct Event<'a> {
    pub uid: &'a str,
    pub summary: &'a str,
    pub start: Timestamp,
    pub minutes: i64,
    /// More properties (`RRULE:...`, `ORGANIZER:...`), CRLF-separated, or empty.
    pub extra: &'a str,
}

impl Event<'_> {
    /// The VEVENT, CRLF line ends.
    pub(crate) fn vevent(&self) -> String {
        let end = self.start + SignedDuration::from_mins(self.minutes);
        let extra = if self.extra.is_empty() {
            String::new()
        } else {
            format!("{}\r\n", self.extra)
        };
        format!(
            "BEGIN:VEVENT\r\nUID:{}\r\nDTSTAMP:{}\r\nDTSTART:{}\r\nDTEND:{}\r\nSUMMARY:{}\r\n\
             {extra}END:VEVENT\r\n",
            self.uid,
            utc(Timestamp::now()),
            utc(self.start),
            utc(end),
            self.summary
        )
    }
}

/// A VCALENDAR around `components`, with `method` (iMIP) if given.
pub(crate) fn vcalendar(method: Option<&str>, components: &str) -> String {
    let method = method.map_or_else(String::new, |method| format!("METHOD:{method}\r\n"));
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Hermod//dev seed//EN\r\n{method}\
         {components}END:VCALENDAR\r\n"
    )
}

fn all_day(uid: &str, summary: &str, start: Timestamp, days: i64) -> String {
    let end = start + SignedDuration::from_hours(24 * days);
    format!(
        "BEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:{}\r\nDTSTART;VALUE=DATE:{}\r\n\
         DTEND;VALUE=DATE:{}\r\nSUMMARY:{summary}\r\nEND:VEVENT\r\n",
        utc(Timestamp::now()),
        day(start),
        day(end)
    )
}

/// The organizer Bob and attendee Alice of the invitations and of `team-lunch`.
pub(crate) fn meeting(alice_status: &str) -> String {
    format!(
        "ORGANIZER;CN=Bob Example:mailto:{}\r\nATTENDEE;CN=Alice Example;ROLE=REQ-PARTICIPANT;\
         PARTSTAT={alice_status};RSVP=TRUE:mailto:{}",
        address("bob"),
        address("alice")
    )
}

/// The event that a seeded mail cancels (it is in Alice's calendar).
pub(crate) const TEAM_LUNCH: &str = "team-lunch@hermod-dev";

fn vcard(uid: &str, name: &str, family_given: &str, emails: &[&str], extra: &str) -> String {
    let emails = emails.iter().fold(String::new(), |mut lines, email| {
        let _ = write!(lines, "EMAIL;TYPE=INTERNET:{email}\r\n");
        lines
    });
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\nN:{family_given};;;\r\n\
         {emails}{extra}END:VCARD\r\n"
    )
}

/// UID, full name, `N` (family;given), addresses, more properties: people with odd names too.
const CONTACTS: &[(&str, &str, &str, &[&str], &str)] = &[
    (
        "bob",
        "Bob Example",
        "Example;Bob",
        &["bob@example.test"],
        "ORG:Hermod Test Lab\r\n",
    ),
    (
        "carol",
        "Carol Pop",
        "Pop;Carol",
        &["carol@example.test"],
        "",
    ),
    (
        "dave",
        "Dave Wrongpass",
        "Wrongpass;Dave",
        &["dave@example.test"],
        "",
    ),
    (
        "frank",
        "Frank Autocrypt",
        "Autocrypt;Frank",
        &["frank@example.test"],
        "",
    ),
    (
        "zoe",
        "Zoë Ünicode-Müller",
        "Ünicode-Müller;Zoë",
        &["zoe@example.net"],
        "TEL;TYPE=CELL:+49 170 0000000\r\n",
    ),
    (
        "obrien",
        "Pat O'Brien, Jr.",
        "O'Brien;Pat",
        &["pat.obrien@example.org"],
        "",
    ),
    (
        "lead",
        "Team Lead",
        "Lead;Team",
        &["lead@example.org", "lead.private@example.net"],
        "ORG:Example Org\r\nTITLE:Team Lead\r\n",
    ),
    (
        "quoted",
        "\"Quoted\" Name",
        "Name;Quoted",
        &["quoted@example.org"],
        "",
    ),
];

fn nextcloud(settings: &Settings) -> Dav<'_> {
    Dav {
        container: &settings.nextcloud,
        port: 80,
        user: "alice",
        password: &settings.cloud,
    }
}

/// Another client adds an event tomorrow at 11:00 UTC to Alice's Personal calendar.
pub(crate) fn add_event(settings: &Settings, summary: &str) -> Result<()> {
    let uid = format!("added-{}@hermod-dev", Timestamp::now().as_second());
    let event = Event {
        uid: &uid,
        summary,
        start: at(1, 11)?,
        minutes: 30,
        extra: "",
    };
    let path = format!("/remote.php/dav/calendars/alice/personal/{uid}.ics");
    nextcloud(settings).put(
        &path,
        "text/calendar; charset=utf-8",
        &vcalendar(None, &event.vevent()),
    )
}

/// Another client stores a contact in Alice's address book; its UID is the address' local
/// part, so `bob@example.test` changes Bob.
pub(crate) fn put_contact(settings: &Settings, name: &str, email: &str) -> Result<()> {
    let uid: String = email
        .split('@')
        .next()
        .unwrap_or(email)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    let family_given = name.rsplit_once(' ').map_or_else(
        || name.to_owned(),
        |(given, family)| format!("{family};{given}"),
    );
    let card = vcard(&uid, name, &family_given, &[email], "");
    let path = format!("/remote.php/dav/addressbooks/users/alice/contacts/{uid}.vcf");
    nextcloud(settings).put(&path, "text/vcard; charset=utf-8", &card)
}

/// Alice's address book and calendars on Nextcloud.
pub(crate) fn seed_nextcloud(settings: &Settings) -> Result<()> {
    let dav = nextcloud(settings);
    // Nextcloud makes the default address book and calendar when the homes are first listed.
    for home in [
        "/remote.php/dav/addressbooks/users/alice/",
        "/remote.php/dav/calendars/alice/",
    ] {
        dav.send("PROPFIND", home, "application/xml", "")?;
    }
    let book = "/remote.php/dav/addressbooks/users/alice/contacts";
    for (uid, name, family_given, emails, extra) in CONTACTS {
        let card = vcard(uid, name, family_given, emails, extra);
        dav.put(
            &format!("{book}/{uid}.vcf"),
            "text/vcard; charset=utf-8",
            &card,
        )?;
    }
    let personal = "/remote.php/dav/calendars/alice/personal";
    for (name, event) in personal_events()? {
        dav.put(
            &format!("{personal}/{name}.ics"),
            "text/calendar; charset=utf-8",
            &event,
        )?;
    }
    let work = "/remote.php/dav/calendars/alice/work";
    dav.make_calendar(&format!("{work}/"), "Work", "#3A7BD5")?;
    for (name, event) in work_events()? {
        dav.put(
            &format!("{work}/{name}.ics"),
            "text/calendar; charset=utf-8",
            &event,
        )?;
    }
    Ok(())
}

fn personal_events() -> Result<Vec<(&'static str, String)>> {
    let lunch = Event {
        uid: TEAM_LUNCH,
        summary: "Team lunch (cancelled by mail)",
        start: at(2, 12)?,
        minutes: 60,
        extra: &format!("SEQUENCE:0\r\n{}", meeting("ACCEPTED")),
    };
    let dentist = Event {
        uid: "dentist@hermod-dev",
        summary: "Dentist",
        start: at(1, 8)?,
        minutes: 45,
        extra: "LOCATION:Main Street 1",
    };
    let yoga = Event {
        uid: "yoga@hermod-dev",
        summary: "Yoga (every Tuesday and Thursday)",
        start: at(-7, 17)?,
        minutes: 60,
        extra: "RRULE:FREQ=WEEKLY;BYDAY=TU,TH;COUNT=20",
    };
    let standup = Event {
        uid: "standup@hermod-dev",
        summary: "Daily stand-up (one day skipped)",
        start: at(-2, 9)?,
        minutes: 15,
        extra: &format!("RRULE:FREQ=DAILY;COUNT=14\r\nEXDATE:{}", utc(at(3, 9)?)),
    };
    Ok(vec![
        ("team-lunch", vcalendar(None, &lunch.vevent())),
        ("dentist", vcalendar(None, &dentist.vevent())),
        ("yoga", vcalendar(None, &yoga.vevent())),
        ("standup", vcalendar(None, &standup.vevent())),
        (
            "holiday",
            vcalendar(
                None,
                &all_day(
                    "holiday@hermod-dev",
                    "Holiday (all day, 3 days)",
                    at(5, 0)?,
                    3,
                ),
            ),
        ),
    ])
}

fn work_events() -> Result<Vec<(&'static str, String)>> {
    let review = Event {
        uid: "release-review@hermod-dev",
        summary: "Release review",
        start: at(1, 14)?,
        minutes: 90,
        extra: "LOCATION:Room 4.2\r\nDESCRIPTION:Bring the checklist.",
    };
    let monthly = Event {
        uid: "monthly@hermod-dev",
        summary: "Monthly planning",
        start: at(-20, 13)?,
        minutes: 60,
        extra: "RRULE:FREQ=MONTHLY;COUNT=6",
    };
    Ok(vec![
        ("release-review", vcalendar(None, &review.vevent())),
        ("monthly", vcalendar(None, &monthly.vevent())),
        (
            "conference",
            vcalendar(
                None,
                &all_day("conference@hermod-dev", "Conference", at(8, 0)?, 2),
            ),
        ),
    ])
}

/// A second calendar for Alice on Radicale.
pub(crate) fn seed_radicale(settings: &Settings) -> Result<()> {
    let dav = Dav {
        container: &settings.radicale,
        port: 5232,
        user: "alice",
        password: &settings.radicale_password,
    };
    let calendar = "/alice/radicale-calendar";
    dav.make_calendar(&format!("{calendar}/"), "Radicale", "#2E9E5B")?;
    let climbing = Event {
        uid: "climbing@hermod-dev",
        summary: "Climbing (Radicale, weekly)",
        start: at(-3, 18)?,
        minutes: 120,
        extra: "RRULE:FREQ=WEEKLY;COUNT=8",
    };
    let call = Event {
        uid: "call@hermod-dev",
        summary: "Call with the landlord (Radicale)",
        start: at(2, 16)?,
        minutes: 30,
        extra: "",
    };
    for (name, event) in [
        ("climbing", vcalendar(None, &climbing.vevent())),
        ("call", vcalendar(None, &call.vevent())),
    ] {
        dav.put(
            &format!("{calendar}/{name}.ics"),
            "text/calendar; charset=utf-8",
            &event,
        )?;
    }
    Ok(())
}
