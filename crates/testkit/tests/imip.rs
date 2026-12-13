//! Invitations (iMIP) end to end through real servers: an organizer's REQUEST arrives over IMAP
//! (Dovecot), the answer is PUT into the calendar on Nextcloud or Radicale and the REPLY goes
//! out through SMTP (Postfix) into the organizer's INBOX; then one occurrence of a recurring
//! series is declined from the calendar, its REPLY naming that occurrence. The organizer's
//! side: on Radicale (no scheduling) Hermod mails the invitation, update and cancellation
//! through Postfix; Nextcloud schedules itself, so Hermod mails nothing there.
//!
//! `scripts/integration.sh imip` (it removes the containers afterwards)
#![cfg(feature = "it")]

use hermod_engine::{
    AccountId, AgendaQuery, CalendarId, DavAccountConfig, Engine, EngineSettings, Error,
    EventDraft, EventId, InvitationMethod, InvitationResponse, InvitationsBy, MessageId,
    OccurrenceRef, Participation, PasswordSource, Person, TlsConnector,
};
use hermod_testkit::accounts::{account_id, eventually, imap_account, message};
use hermod_testkit::dav::{self, DavServer, USER};
use hermod_testkit::mail::{self, MailServer, PASSWORD};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

fn cloud() -> AccountId {
    AccountId::new("cloud").expect("account id")
}

/// The mail password for the mail account, the DAV one for the DAV account.
struct ByAccount {
    dav: String,
}

impl PasswordSource for ByAccount {
    fn password(&self, account: &AccountId) -> Result<String, Error> {
        Ok(if *account == cloud() {
            self.dav.clone()
        } else {
            PASSWORD.to_owned()
        })
    }

    fn rejected(&self, account: &AccountId, _password: &str) {
        panic!("the password of {account} was refused");
    }
}

/// Next year.
fn year() -> i16 {
    jiff::tz::TimeZone::UTC
        .to_datetime(jiff::Timestamp::now())
        .year()
        + 1
}

/// The users: `me` is invited by `organizer` (both test users of the mail server).
#[derive(Clone, Copy)]
struct People {
    me: &'static str,
    organizer: &'static str,
}

/// An invitation by the organizer to me and Bob (`rule`: an RRULE line or nothing).
fn request(people: People, uid: &str, summary: &str, rule: &str) -> String {
    let year = year();
    let organizer = mail::address(people.organizer);
    let me = mail::address(people.me);
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Org//EN\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n\
         UID:{uid}\r\nSEQUENCE:0\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART:{year}0510T100000Z\r\nDTEND:{year}0510T110000Z\r\n{rule}SUMMARY:{summary}\r\n\
         ORGANIZER;CN=Organizer:mailto:{organizer}\r\n\
         ATTENDEE;CN=Me;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{me}\r\n\
         ATTENDEE;CN=Bob;PARTSTAT=NEEDS-ACTION:mailto:bob@example.org\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

/// The mail carrying `calendar` (text and `text/calendar; method=REQUEST`).
fn imip_mail(people: People, subject: &str, calendar: &str) -> String {
    let id: String = subject
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    format!(
        "From: Organizer <{}>\r\nTo: {}\r\nSubject: {subject}\r\n\
         Date: Thu, 10 Dec 2026 10:00:00 +0000\r\nMessage-ID: <{id}@example.test>\r\n\
         MIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=\"b\"\r\n\r\n\
         --b\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{subject}\r\n\
         --b\r\nContent-Type: text/calendar; method=REQUEST; charset=utf-8\r\n\r\n\
         {calendar}--b--\r\n",
        mail::address(people.organizer),
        mail::address(people.me),
    )
}

struct Setup<'a> {
    mail: &'static MailServer,
    dav: &'a DavServer,
    people: People,
    _data: TempDir,
    engine: Engine<TlsConnector>,
}

impl<'a> Setup<'a> {
    fn new(mail: &'static MailServer, dav: &'a DavServer, people: People) -> Self {
        let data = TempDir::new().expect("temp dir");
        let passwords = Arc::new(ByAccount {
            dav: dav.password.clone(),
        });
        let account = DavAccountConfig {
            id: cloud(),
            url: dav.url(),
            username: USER.to_owned(),
            contacts: false,
            calendars: true,
            insecure_plain_loopback: true,
            invitations_by: hermod_engine::InvitationsBy::default(),
            collections: hermod_engine::DavCollections::default(),
        };
        let engine = Engine::open(
            data.path(),
            vec![imap_account(mail, people.me)],
            TlsConnector::new(passwords),
            EngineSettings::default(),
        )
        .expect("open engine")
        .with_dav_accounts(vec![account])
        .expect("DAV account");
        Self {
            mail,
            dav,
            people,
            _data: data,
            engine,
        }
    }

    async fn sync(&self) {
        self.engine.sync(&account_id()).await.expect("mail sync");
        self.engine.sync_dav(&cloud()).await.expect("DAV sync");
    }

    /// Delivers the invitation to me and syncs; returns the stored message.
    async fn receive(&self, subject: &str, calendar: &str) -> MessageId {
        let raw = imip_mail(self.people, subject, calendar);
        self.mail.deliver(self.people.me, "INBOX", &raw).await;
        self.sync().await;
        MessageId(message(&self.engine, "INBOX", subject).await.id)
    }

    async fn calendar(&self) -> CalendarId {
        let calendars = self.engine.calendars().await.expect("calendars");
        let found = calendars
            .iter()
            .find(|calendar| calendar.name == "Personal");
        CalendarId(
            found
                .unwrap_or_else(|| panic!("Personal in {calendars:?}"))
                .id,
        )
    }

    /// The raw REPLY with `subject` once it is in the organizer's INBOX.
    async fn reply(&self, subject: &str) -> String {
        let organizer = self.people.organizer;
        eventually(
            &format!("{subject:?} in {organizer}'s INBOX"),
            Duration::from_secs(30),
            || async {
                self.mail
                    .doveadm(
                        organizer,
                        &["search"],
                        &["mailbox", "INBOX", "subject", subject],
                    )
                    .await
                    .lines()
                    .count()
                    == 1
            },
        )
        .await;
        let arguments = ["text", "mailbox", "INBOX", "subject", subject];
        self.mail.doveadm(organizer, &["fetch"], &arguments).await
    }

    /// What the server stores for the event with `uid` (its path ends in the stored id).
    async fn stored(&self, event: EventId) -> String {
        let id = self.engine.event(event).await.expect("stored").remote_id;
        let path = match id.strip_prefix("http://") {
            Some(rest) => rest[rest.find('/').unwrap_or(0)..].to_owned(),
            None => id,
        };
        self.dav.get(&path).await
    }

    /// The occurrences of next May (UTC).
    async fn may(&self) -> Vec<hermod_engine::AgendaItem> {
        let start = jiff::tz::TimeZone::UTC
            .to_timestamp(jiff::civil::date(year(), 5, 1).at(0, 0, 0, 0))
            .expect("1 May")
            .as_second();
        let end = start + 40 * 86_400;
        let query = AgendaQuery {
            start,
            end,
            local_start: start,
            local_end: end,
        };
        self.engine.agenda(query).await.expect("agenda")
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

/// Accepting the REQUEST: the copy with my answer on the calendar server, the REPLY in the
/// organizer's INBOX.
async fn accepts_an_invitation(setup: &Setup<'_>) {
    let message = setup
        .receive(
            "Invitation: Kickoff",
            &request(setup.people, "kickoff-1", "Kickoff", ""),
        )
        .await;
    let invitation = setup.engine.invitation(message, 0).await.expect("read");
    let invitation = invitation.expect("an invitation");
    assert_eq!(invitation.method, InvitationMethod::Request);
    assert!(!invitation.sender_mismatch);
    assert_eq!(
        invitation.my_participation,
        Some(Participation::NeedsAction)
    );
    setup
        .engine
        .respond_to_invitation(
            message,
            InvitationResponse::Accept,
            Some(setup.calendar().await),
            false,
        )
        .await
        .expect("accept");
    setup.sync().await;
    let event = EventId(setup.may().await[0].event);
    let copy = setup.stored(event).await;
    let me = mail::address(setup.people.me);
    assert_has(
        &copy,
        &[
            "UID:kickoff-1",
            "PARTSTAT=ACCEPTED",
            "SCHEDULE-AGENT=CLIENT",
            &me,
        ],
    );
    assert!(!copy.contains("METHOD:"), "{copy}");

    let reply = setup.reply("Accepted: Kickoff").await;
    assert_has(
        &reply,
        &["METHOD:REPLY", "UID:kickoff-1", "PARTSTAT=ACCEPTED", &me],
    );
    assert!(
        !reply.contains("bob@example.org"),
        "only my attendee: {reply}"
    );
    shows_my_answer(setup, message).await;
}

/// The invitation shows the stored copy with my answer.
async fn shows_my_answer(setup: &Setup<'_>, message: MessageId) {
    let again = setup.engine.invitation(message, 0).await.expect("read");
    let stored = again
        .and_then(|invitation| invitation.stored)
        .expect("stored");
    assert_eq!(stored.participation, Some(Participation::Accepted));
}

/// A weekly series accepted, then its second occurrence declined from the calendar: the copy
/// gets an override, the REPLY names the occurrence.
async fn declines_one_occurrence(setup: &Setup<'_>) {
    let rule = "RRULE:FREQ=WEEKLY;COUNT=4\r\n";
    let message = setup
        .receive(
            "Invitation: Standup",
            &request(setup.people, "standup-1", "Standup", rule),
        )
        .await;
    setup
        .engine
        .respond_to_invitation(
            message,
            InvitationResponse::Accept,
            Some(setup.calendar().await),
            false,
        )
        .await
        .expect("accept the series");
    setup.sync().await;
    setup.reply("Accepted: Standup").await;
    let items = setup.may().await;
    let standups: Vec<_> = items
        .iter()
        .filter(|item| item.summary.as_deref() == Some("Standup"))
        .collect();
    assert_eq!(standups.len(), 4, "{items:?}");
    let event = EventId(standups[1].event);
    let second = OccurrenceRef {
        start: standups[1].start,
        floating: standups[1].floating,
    };
    setup
        .engine
        .respond_to_event(event, Some(second), InvitationResponse::Decline)
        .await
        .expect("decline one");
    setup.sync().await;
    let copy = setup.stored(event).await;
    let recurrence = format!("RECURRENCE-ID:{}0517T100000Z", year());
    assert_has(
        &copy,
        &[
            "RRULE:FREQ=WEEKLY",
            &recurrence,
            "PARTSTAT=DECLINED",
            "PARTSTAT=ACCEPTED",
        ],
    );
    let reply = setup.reply("Declined: Standup").await;
    assert_has(&reply, &["METHOD:REPLY", &recurrence, "PARTSTAT=DECLINED"]);
    assert!(!reply.contains("RRULE"), "{reply}");
}

async fn answers_invitations(dav: &DavServer, people: People) {
    let setup = Setup::new(mail::shared().await, dav, people);
    accepts_an_invitation(&setup).await;
    declines_one_occurrence(&setup).await;
    setup.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn invitations_are_answered_through_nextcloud_and_postfix() {
    let people = People {
        me: "nina",
        organizer: "oscar",
    };
    answers_invitations(&*dav::nextcloud().await, people).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn invitations_are_answered_through_radicale_and_postfix() {
    let people = People {
        me: "pat",
        organizer: "quinn",
    };
    answers_invitations(&*dav::radicale().await, people).await;
}

impl Setup<'_> {
    /// My new event `summary` on 12 May next year, 10:00 to 11:00 UTC, with `attendee` (a
    /// user of the mail server) invited.
    async fn draft(&self, summary: &str, attendee: &str) -> EventDraft {
        let year = year();
        EventDraft {
            calendar: self.calendar().await.0,
            summary: summary.to_owned(),
            location: String::new(),
            description: String::new(),
            all_day: false,
            start: format!("{year}-05-12T10:00"),
            end: format!("{year}-05-12T11:00"),
            time_zone: Some("UTC".to_owned()),
            repeat: None,
            custom_repeat: false,
            reminder_minutes: None,
            attendees: vec![Person {
                name: Some("Attendee".to_owned()),
                email: mail::address(attendee),
            }],
        }
    }

    /// The change reaches the calendar server, then the outbox goes out.
    async fn land(&self) {
        self.engine.sync_dav(&cloud()).await.expect("DAV sync");
        self.engine.sync(&account_id()).await.expect("mail sync");
    }

    /// The calendar part of the mail `subject` once it is in `user`'s INBOX.
    async fn mailed_to(&self, user: &str, subject: &str) -> String {
        eventually(
            &format!("{subject:?} in {user}'s INBOX"),
            Duration::from_secs(30),
            || async {
                self.mail
                    .doveadm(user, &["search"], &["mailbox", "INBOX", "subject", subject])
                    .await
                    .lines()
                    .count()
                    == 1
            },
        )
        .await;
        let arguments = ["text", "mailbox", "INBOX", "subject", subject];
        let fetched = self.mail.doveadm(user, &["fetch"], &arguments).await;
        let raw = fetched
            .strip_prefix("text:")
            .unwrap_or(&fetched)
            .trim_start();
        let parts = hermod_mime::calendar_parts(raw.as_bytes());
        assert_eq!(parts.len(), 1, "{fetched}");
        parts[0].text.replace("\r\n ", "").replace("\n ", "")
    }

    /// How many messages about `summary` `user` has in the INBOX.
    async fn told(&self, user: &str, summary: &str) -> usize {
        self.mail.count(user, "INBOX", &["subject", summary]).await
    }
}

/// Radicale does not schedule: Hermod mails the invitation, the update and the cancellation
/// itself once the server has each change, and the copy there tells a server to keep out.
async fn invites_by_mail(setup: &Setup<'_>, attendee: &str) {
    let me = mail::address(setup.people.me);
    let draft = setup.draft("Site visit", attendee).await;
    let plan = setup
        .engine
        .invitation_plan(None, None, Some(&draft))
        .await
        .expect("plan");
    assert!(!plan.by_server && plan.invited.len() == 1, "{plan:?}");
    let event = setup.engine.create_event(&draft).await.expect("create");
    setup.land().await;
    let request = setup.mailed_to(attendee, "Invitation: Site visit").await;
    assert_has(
        &request,
        &[
            "METHOD:REQUEST",
            "SEQUENCE:0",
            &me,
            &mail::address(attendee),
        ],
    );
    let copy = setup.stored(event).await;
    assert_eq!(copy.matches("SCHEDULE-AGENT=CLIENT").count(), 2, "{copy}");

    let mut moved = draft.clone();
    moved.start = moved.start.replace("T10:00", "T14:00");
    moved.end = moved.end.replace("T11:00", "T15:00");
    setup
        .engine
        .update_event(event, None, &moved)
        .await
        .expect("move");
    setup.land().await;
    let update = setup
        .mailed_to(attendee, "Updated invitation: Site visit")
        .await;
    assert_has(&update, &["METHOD:REQUEST", "SEQUENCE:1", "T140000"]);

    setup.engine.delete_event(event).await.expect("delete");
    setup.land().await;
    let cancel = setup.mailed_to(attendee, "Cancelled: Site visit").await;
    assert_has(
        &cancel,
        &["METHOD:CANCEL", "SEQUENCE:2", "STATUS:CANCELLED"],
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn my_event_on_radicale_invites_its_attendee_by_mail() {
    let dav = dav::radicale().await;
    let people = People {
        me: "rita",
        organizer: "rita",
    };
    let setup = Setup::new(mail::shared().await, &dav, people);
    setup.sync().await;
    invites_by_mail(&setup, "sam").await;
    setup.engine.shutdown().await;
}

/// Left to Hermod, deleting `event`, which Nextcloud scheduled: Hermod marks Nextcloud's copy
/// SCHEDULE-AGENT=CLIENT first (Nextcloud takes it), then deletes it and mails the only
/// cancellation.
async fn deletes_with_a_mark(setup: &Setup<'_>, event: EventId) {
    choose(setup, InvitationsBy::Hermod).await;
    setup.engine.delete_event(event).await.expect("delete");
    setup.land().await;
    let cancel = setup.mailed_to("leo", "Cancelled: Budget review").await;
    assert_has(&cancel, &["METHOD:CANCEL", "STATUS:CANCELLED"]);
    let conflicts = setup.engine.dav_conflicts().await.expect("conflicts");
    assert!(
        conflicts.is_empty(),
        "Nextcloud took the marked copy: {conflicts:?}"
    );
    assert_eq!(setup.told("leo", "Cancelled: Budget review").await, 1);
}

/// From now on the calendar account's invitations are sent `by`.
async fn choose(setup: &Setup<'_>, by: InvitationsBy) {
    let mut account = setup.engine.config().dav[0].clone();
    account.invitations_by = by;
    setup
        .engine
        .update_dav_account(account)
        .await
        .expect("choose who sends");
}

/// Whether Nextcloud scheduled the event: it writes SCHEDULE-STATUS on the attendees it
/// delivered to (or tried to).
fn scheduled(copy: &str) -> bool {
    copy.replace("\r\n ", "")
        .replace("\n ", "")
        .contains("SCHEDULE-STATUS=")
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn my_event_on_nextcloud_is_left_to_its_scheduling_for_my_address() {
    let dav = dav::nextcloud().await;
    let people = People {
        me: "tom",
        organizer: "tom",
    };
    let setup = Setup::new(mail::shared().await, &dav, people);
    setup.sync().await;

    // Nextcloud schedules, but the user there has no address of mine: Hermod mails.
    let draft = setup.draft("Design review", "leo").await;
    let plan = setup
        .engine
        .invitation_plan(None, None, Some(&draft))
        .await
        .expect("plan");
    assert!(!plan.by_server && plan.organizer_unknown, "{plan:?}");
    let unknown = setup.engine.create_event(&draft).await.expect("create");
    setup.land().await;
    setup.mailed_to("leo", "Invitation: Design review").await;
    let copy = setup.stored(unknown).await;
    assert!(copy.contains("SCHEDULE-AGENT=CLIENT"), "{copy}");
    assert!(!scheduled(&copy), "Nextcloud left it alone: {copy}");

    // Left to Nextcloud anyway (the account set to the server), it tells nobody: it takes the
    // user for an attendee of someone else's event. That is why Automatic checks the address.
    choose(&setup, InvitationsBy::Server).await;
    let silent = setup.draft("Silent review", "leo").await;
    let silent = setup.engine.create_event(&silent).await.expect("create");
    setup.land().await;
    let copy = setup.stored(silent).await;
    eprintln!("organizer unknown to Nextcloud, its copy:\n{copy}");
    assert!(
        !copy.contains("SCHEDULE-AGENT") && !scheduled(&copy),
        "{copy}"
    );
    choose(&setup, InvitationsBy::Automatic).await;

    // Once the user's address on Nextcloud is mine, it schedules for it, and Hermod mails
    // nothing.
    dav.set_email(&mail::address(setup.people.me)).await;
    setup.sync().await;
    let known_draft = setup.draft("Budget review", "leo").await;
    let plan = setup
        .engine
        .invitation_plan(None, None, Some(&known_draft))
        .await
        .expect("plan");
    assert!(plan.by_server && plan.from.is_none(), "{plan:?}");
    let known = setup
        .engine
        .create_event(&known_draft)
        .await
        .expect("create");
    setup.land().await;
    let copy = setup.stored(known).await;
    eprintln!("scheduled by Nextcloud, its copy:\n{copy}");
    assert!(!copy.contains("SCHEDULE-AGENT"), "{copy}");
    assert!(scheduled(&copy), "Nextcloud scheduled it: {copy}");
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(setup.told("leo", "Budget review").await, 0);

    deletes_with_a_mark(&setup, known).await;
    choose(&setup, InvitationsBy::Automatic).await;
    setup.engine.shutdown().await;
}

/// Whether Nextcloud sent (or tried to send, without a mail server of its own) my answer: it
/// writes SCHEDULE-STATUS on the ORGANIZER of my copy for the REPLY it delivered.
fn answered_by_server(copy: &str) -> bool {
    copy.replace("\r\n ", "")
        .replace("\n ", "")
        .lines()
        .any(|line| line.starts_with("ORGANIZER") && line.contains("SCHEDULE-STATUS="))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker (scripts/integration.sh)"]
async fn on_nextcloud_the_server_sends_my_answer_to_a_new_invitation() {
    let dav = dav::nextcloud().await;
    let people = People {
        me: "mia",
        organizer: "ken",
    };
    let setup = Setup::new(mail::shared().await, &dav, people);
    dav.set_email(&mail::address(people.me)).await;
    setup.sync().await;

    // A new copy sends no reply while it is unanswered (on every sabre/dav server), so the
    // reply Hermod's answer gets is the only one. Nextcloud 33 and later (sabre/vobject patched
    // as 4.5.8) reply to a new copy that is answered already; older ones never do.
    let control = |uid: &str, partstat: &str| {
        request(people, uid, "Control", "")
            .replace("METHOD:REQUEST\r\n", "")
            .replace("PARTSTAT=NEEDS-ACTION;RSVP=TRUE", partstat)
    };
    dav.put_event("control-1", &control("control-1", "PARTSTAT=NEEDS-ACTION"))
        .await;
    let unanswered = dav.get(&dav.event_path("control-1")).await;
    assert!(!answered_by_server(&unanswered), "{unanswered}");
    dav.put_event("control-2", &control("control-2", "PARTSTAT=ACCEPTED"))
        .await;
    let answered = dav.get(&dav.event_path("control-2")).await;
    eprintln!("created with an answer, Nextcloud's copy:\n{answered}");
    assert!(answered_by_server(&answered), "{answered}");

    // Hermod creates the copy unanswered, then answers it: Nextcloud replies to the change,
    // and Hermod mails nothing.
    let message = setup
        .receive(
            "Invitation: Roadmap",
            &request(people, "roadmap-1", "Roadmap", ""),
        )
        .await;
    let calendar = setup.calendar().await;
    let invitation = setup.engine.invitation(message, 0).await.expect("read");
    let invitation = invitation.expect("an invitation");
    assert!(
        invitation.server_answers.contains(&calendar.0),
        "{invitation:?}"
    );
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, Some(calendar), false)
        .await
        .expect("accept");
    setup.sync().await;
    let items = setup.may().await;
    let roadmap = items
        .iter()
        .find(|item| item.summary.as_deref() == Some("Roadmap"))
        .expect("Roadmap in the calendar");
    let copy = setup.stored(EventId(roadmap.event)).await;
    eprintln!("answered by Nextcloud, its copy:\n{copy}");
    assert_has(&copy, &["UID:roadmap-1", "PARTSTAT=ACCEPTED"]);
    assert!(!copy.contains("SCHEDULE-AGENT"), "{copy}");
    assert!(answered_by_server(&copy), "Nextcloud replied: {copy}");
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(setup.told(people.organizer, "Roadmap").await, 0);
    setup.engine.shutdown().await;
}
