//! Invitations in mail (iMIP) against the fake IMAP/SMTP and DAV servers: reading a REQUEST
//! with conflicts, accepting it (the copy PUT into the calendar, the REPLY queued in the
//! outbox), a conflict when the server's copy changed, a CANCEL applied (and refused from
//! someone else), an attendee's REPLY applied to the user's own event, and a sender that is not
//! the organizer.

use chrono::Datelike;
use hermod_engine::fake::{FakeConnector, FakeDavServer, FakeServer, QRESYNC};
use hermod_engine::{
    AccountConfig, AccountId, AgendaQuery, BackendError, CancelAction, ConnectionSecurity,
    DavAccountConfig, Engine, EngineSettings, Error, EventId, ImapServer, Incoming, Invitation,
    InvitationMethod, InvitationResponse, MessageId, OccurrenceRef, Participation, PasswordSource,
    Sender, SmtpServer,
};
use hermod_imap::SpecialUse;
use std::sync::Arc;
use tempfile::TempDir;

fn work() -> AccountId {
    AccountId::new("work").expect("account id")
}

fn cloud() -> AccountId {
    AccountId::new("cloud").expect("account id")
}

struct Password;

impl PasswordSource for Password {
    fn password(&self, _account: &AccountId) -> Result<String, Error> {
        Ok("secret".to_owned())
    }

    fn rejected(&self, _account: &AccountId, _password: &str) {}
}

fn mail_account() -> AccountConfig {
    AccountConfig {
        id: work(),
        incoming: Incoming::Imap(ImapServer {
            host: "imap.example.invalid".to_owned(),
            port: 993,
            security: ConnectionSecurity::Tls,
            username: "ada".to_owned(),
        }),
        smtp: Some(SmtpServer {
            host: "smtp.example.invalid".to_owned(),
            port: 587,
            security: ConnectionSecurity::StartTls,
            username: "ada".to_owned(),
        }),
        sender: Some(Sender {
            name: Some("Ada Lovelace".to_owned()),
            email: "ada@example.invalid".to_owned(),
        }),
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings {
            authserv_id: Some("mx.example.invalid".to_owned()),
            ..hermod_engine::AuthenticationSettings::default()
        },
        invitation_calendar: None,
    }
}

/// What the user's own server adds to mail whose `From` domain passed DMARC.
const AUTHENTICATED: &str = "Authentication-Results: mx.example.invalid; dkim=pass; dmarc=pass\r\n";

/// `YYYYMMDD` of 10 March next year (inside the expansion window).
fn day() -> String {
    format!("{}0310", chrono::Utc::now().year() + 1)
}

/// An event by Olga with Ada and Bob invited (`method` None: as stored in a calendar).
fn event(method: Option<&str>, sequence: u32, organizer: &str, extra: &str) -> String {
    let day = day();
    let method = method.map_or_else(String::new, |method| format!("METHOD:{method}\r\n"));
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Org//EN\r\n{method}BEGIN:VEVENT\r\n\
         UID:planning-1\r\nSEQUENCE:{sequence}\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART:{day}T100000Z\r\nDTEND:{day}T110000Z\r\nSUMMARY:Planning\r\n\
         LOCATION:Room 1\r\nORGANIZER;CN=Olga:mailto:{organizer}\r\n\
         ATTENDEE;CN=Ada;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:ada@example.invalid\r\n\
         ATTENDEE;CN=Bob;PARTSTAT=NEEDS-ACTION:mailto:bob@example.invalid\r\n\
         {extra}END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

/// A message from `from` carrying `calendar` (iMIP: text and `text/calendar`).
fn imip_mail(from: &str, subject: &str, method: &str, calendar: &str) -> Vec<u8> {
    format!(
        "From: {from}\r\nTo: ada@example.invalid\r\nSubject: {subject}\r\n\
         Message-ID: <{subject}@example.invalid>\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/alternative; boundary=\"b\"\r\n\r\n\
         --b\r\nContent-Type: text/plain\r\n\r\n{subject}\r\n\
         --b\r\nContent-Type: text/calendar; method={method}; charset=utf-8\r\n\r\n\
         {calendar}--b--\r\n"
    )
    .into_bytes()
}

struct Setup {
    _directory: TempDir,
    mail: FakeServer,
    dav: FakeDavServer,
    calendar: String,
    engine: Engine<FakeConnector>,
}

impl Setup {
    async fn new() -> Self {
        let directory = TempDir::new().expect("temp dir");
        let dav = FakeDavServer::start("ada", "secret").await;
        let calendar = dav.calendar("personal");
        let mail = FakeServer::new(QRESYNC);
        mail.add_special_mailbox("Sent", SpecialUse::Sent);
        mail.set_dav_passwords(Arc::new(Password));
        let account = DavAccountConfig {
            id: cloud(),
            url: dav.url(),
            username: "ada".to_owned(),
            contacts: false,
            calendars: true,
            insecure_plain_loopback: false,
            collections: hermod_engine::DavCollections::default(),
        };
        let engine = Engine::open(
            directory.path(),
            vec![mail_account()],
            FakeConnector(mail.clone()),
            EngineSettings::default(),
        )
        .expect("open engine")
        .with_dav_accounts(vec![account])
        .expect("DAV accounts");
        Self {
            _directory: directory,
            mail,
            dav,
            calendar,
            engine,
        }
    }

    /// Delivers the message, syncs mail and calendars; returns the stored message.
    async fn receive(&self, raw: &[u8], subject: &str) -> MessageId {
        self.mail.deliver("INBOX", raw);
        self.sync().await;
        let messages = self
            .engine
            .messages_named(&work(), "INBOX", 0, 100)
            .await
            .expect("messages");
        messages
            .into_iter()
            .find(|message| message.subject.as_deref() == Some(subject))
            .map(|message| MessageId(message.id))
            .expect("message delivered")
    }

    async fn receive_imip(
        &self,
        from: &str,
        subject: &str,
        method: &str,
        calendar: &str,
    ) -> MessageId {
        self.receive(&imip_mail(from, subject, method, calendar), subject)
            .await
    }

    /// Like [`Self::receive_imip`], with the own server's DMARC pass on top.
    async fn receive_authenticated_imip(
        &self,
        from: &str,
        subject: &str,
        method: &str,
        calendar: &str,
    ) -> MessageId {
        let mut raw = AUTHENTICATED.as_bytes().to_vec();
        raw.extend(imip_mail(from, subject, method, calendar));
        self.receive(&raw, subject).await
    }

    async fn invitation(&self, message: MessageId) -> Invitation {
        self.engine
            .invitation(message, 0)
            .await
            .expect("read")
            .expect("an invitation")
    }

    async fn sync(&self) {
        self.engine.sync(&work()).await.expect("mail sync");
        self.engine.sync_dav(&cloud()).await.expect("DAV sync");
    }

    /// Replays the waiting calendar changes.
    async fn replay(&self) {
        self.engine.replay_dav(&cloud()).await.expect("replay");
    }

    /// The stored event and the start of its `index`th occurrence (UTC seconds).
    async fn occurrence(&self, index: usize) -> (EventId, OccurrenceRef) {
        let start = chrono::NaiveDate::parse_from_str(&day(), "%Y%m%d")
            .expect("day")
            .and_hms_opt(0, 0, 0)
            .expect("midnight")
            .and_utc()
            .timestamp();
        let items = self
            .engine
            .agenda(AgendaQuery {
                start,
                end: start + 60 * 86_400,
                local_start: start,
                local_end: start + 60 * 86_400,
            })
            .await
            .expect("agenda");
        let item = &items[index];
        (
            EventId(item.event),
            OccurrenceRef {
                start: item.start,
                floating: item.floating,
            },
        )
    }

    /// The objects in the calendar on the server.
    fn objects(&self) -> Vec<String> {
        self.dav
            .hrefs(&self.calendar)
            .iter()
            .filter_map(|href| self.dav.data(href))
            .collect()
    }
}

/// Ada's copy is in the calendar: no METHOD, her answer, the client schedules, Bob still there.
fn assert_copy(objects: &[String]) {
    let copy = objects
        .iter()
        .find(|object| object.contains("planning-1"))
        .expect("my copy in the calendar");
    assert!(!copy.contains("METHOD"), "{copy}");
    assert!(copy.contains("PARTSTAT=ACCEPTED"), "{copy}");
    assert!(copy.contains("SCHEDULE-AGENT=CLIENT"), "{copy}");
    assert!(
        copy.contains("bob@example.invalid"),
        "the other attendees stay"
    );
}

/// One reply was sent to Olga: METHOD:REPLY with UID and SEQUENCE kept and only Ada as attendee.
fn assert_reply(sent: &[hermod_engine::OutgoingMail]) {
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].recipients, ["olga@example.invalid"]);
    assert_eq!(sent[0].envelope_from, "ada@example.invalid");
    assert!(
        sent[0].raw.contains("Subject: Accepted: Planning"),
        "{}",
        sent[0].raw
    );
    let parts = hermod_mime::calendar_parts(sent[0].raw.as_bytes());
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].method.as_deref(), Some("REPLY"));
    let reply = &parts[0].text;
    assert!(reply.contains("METHOD:REPLY"), "{reply}");
    assert!(reply.contains("UID:planning-1"), "{reply}");
    assert!(reply.contains("SEQUENCE:3"), "{reply}");
    assert!(reply.contains("PARTSTAT=ACCEPTED"), "{reply}");
    assert!(!reply.contains("bob@"), "only my attendee: {reply}");
    assert_eq!(reply.matches("ATTENDEE").count(), 1, "{reply}");
}

#[tokio::test]
async fn accepting_an_invitation_puts_my_copy_and_mails_the_reply_to_the_organizer() {
    let setup = Setup::new().await;
    let day = day();
    // Another event at the same time.
    setup.dav.put(
        &setup.calendar,
        "dentist.ics",
        &format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:dentist\r\n\
             DTSTART:{day}T103000Z\r\nDTEND:{day}T113000Z\r\nSUMMARY:Dentist\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        ),
    );
    let message = setup
        .receive_imip(
            "Olga <olga@example.invalid>",
            "Invitation: Planning",
            "REQUEST",
            &event(Some("REQUEST"), 3, "olga@example.invalid", ""),
        )
        .await;

    let invitation = setup
        .engine
        .invitation(message, 3_600)
        .await
        .expect("read")
        .expect("an invitation");
    assert_eq!(invitation.method, InvitationMethod::Request);
    assert_eq!(invitation.summary.as_deref(), Some("Planning"));
    assert_eq!(invitation.location.as_deref(), Some("Room 1"));
    assert_eq!(invitation.sequence, 3);
    assert!(!invitation.sender_mismatch);
    assert_eq!(
        invitation.me.map(|me| me.email).as_deref(),
        Some("ada@example.invalid")
    );
    assert_eq!(
        invitation.my_participation,
        Some(Participation::NeedsAction)
    );
    assert_eq!(invitation.stored, None);
    let conflicts: Vec<_> = invitation
        .conflicts
        .iter()
        .filter_map(|item| item.summary.as_deref())
        .collect();
    assert_eq!(conflicts, vec!["Dentist"]);
    // Reading changes nothing.
    assert_eq!(setup.objects().len(), 1);

    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await
        .expect("accept");
    assert_copy(&setup.objects());

    setup.engine.sync(&work()).await.expect("send");
    assert_reply(&setup.mail.sent_mail());

    let again = setup.invitation(message).await;
    let stored = again.stored.expect("stored now");
    assert_eq!(stored.participation, Some(Participation::Accepted));
    assert_eq!(stored.calendar_name, "Personal");
    assert!(!again.outdated);
}

#[tokio::test]
async fn an_answer_is_refused_when_the_servers_copy_changed_and_nothing_is_mailed() {
    let setup = Setup::new().await;
    let message = setup
        .receive_imip(
            "olga@example.invalid",
            "Invitation",
            "REQUEST",
            &event(Some("REQUEST"), 0, "olga@example.invalid", ""),
        )
        .await;
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Tentative, None, false)
        .await
        .expect("tentative");
    setup.engine.sync(&work()).await.expect("send");
    assert_eq!(setup.mail.sent_mail().len(), 1);

    // Another client changes the copy: the stored version is outdated.
    let href = setup.dav.hrefs(&setup.calendar)[0].clone();
    let theirs = setup.dav.data(&href).expect("copy");
    setup
        .dav
        .put_foreign(&setup.calendar, &href, &theirs.replace("Room 1", "Room 2"));
    let refused = setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Decline, None, false)
        .await;
    assert!(
        matches!(refused, Err(Error::Backend(BackendError::Conflict))),
        "{refused:?}"
    );
    setup.engine.sync(&work()).await.expect("sync");
    assert_eq!(
        setup.mail.sent_mail().len(),
        1,
        "no reply for a failed answer"
    );
}

#[tokio::test]
async fn a_cancellation_from_the_organizer_is_applied_and_one_from_anyone_else_is_refused() {
    let setup = Setup::new().await;
    setup.dav.put(
        &setup.calendar,
        "planning.ics",
        &event(None, 1, "olga@example.invalid", ""),
    );
    let forged = setup
        .receive_imip(
            "mallory@example.invalid",
            "Forged",
            "CANCEL",
            &event(Some("CANCEL"), 2, "mallory@example.invalid", ""),
        )
        .await;
    let invitation = setup.invitation(forged).await;
    assert_eq!(invitation.method, InvitationMethod::Cancel);
    let refused = setup
        .engine
        .apply_cancellation(forged, CancelAction::Remove, true)
        .await;
    assert!(matches!(refused, Err(Error::Invitation(_))), "{refused:?}");
    assert_eq!(setup.objects().len(), 1);

    let cancel = setup
        .receive_authenticated_imip(
            "Olga <olga@example.invalid>",
            "Cancelled: Planning",
            "CANCEL",
            &event(
                Some("CANCEL"),
                2,
                "olga@example.invalid",
                "STATUS:CANCELLED\r\n",
            ),
        )
        .await;
    let invitation = setup.invitation(cancel).await;
    assert!(!invitation.sender_mismatch);
    assert!(!invitation.unverified);
    assert!(invitation.stored.is_some_and(|stored| !stored.cancelled));
    setup
        .engine
        .apply_cancellation(cancel, CancelAction::MarkCancelled, false)
        .await
        .expect("mark");
    setup.replay().await;
    assert!(setup.objects()[0].contains("STATUS:CANCELLED"));
    setup
        .engine
        .apply_cancellation(cancel, CancelAction::Remove, false)
        .await
        .expect("remove");
    setup.replay().await;
    assert_eq!(setup.objects(), Vec::<String>::new());
}

#[tokio::test]
async fn an_attendees_reply_updates_my_own_event() {
    let setup = Setup::new().await;
    // Ada organizes; Bob is invited.
    let mine = event(None, 0, "ada@example.invalid", "");
    let href = setup.dav.put(&setup.calendar, "mine.ics", &mine);
    let day = day();
    let reply = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Bob//EN\r\nMETHOD:REPLY\r\n\
         BEGIN:VEVENT\r\nUID:planning-1\r\nSEQUENCE:0\r\nDTSTAMP:20260102T000000Z\r\n\
         DTSTART:{day}T100000Z\r\nORGANIZER:mailto:ada@example.invalid\r\n\
         ATTENDEE;CN=Bob;PARTSTAT=DECLINED:mailto:bob@example.invalid\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let message = setup
        .receive_authenticated_imip(
            "Bob <bob@example.invalid>",
            "Declined: Planning",
            "REPLY",
            &reply,
        )
        .await;
    let invitation = setup.invitation(message).await;
    assert_eq!(invitation.method, InvitationMethod::Reply);
    assert_eq!(
        invitation.replier.map(|person| person.email).as_deref(),
        Some("bob@example.invalid")
    );
    assert_eq!(invitation.reply, Some(Participation::Declined));
    assert!(!invitation.sender_mismatch);
    assert_eq!(
        invitation.stored.and_then(|stored| stored.participation),
        Some(Participation::NeedsAction)
    );

    assert!(!invitation.unverified);
    setup
        .engine
        .apply_reply(message, false)
        .await
        .expect("apply");
    setup.replay().await;
    let updated = setup.dav.data(&href).expect("updated");
    assert!(
        updated.contains("PARTSTAT=DECLINED"),
        "Bob's answer is written: {updated}"
    );
    assert!(
        updated.contains("ATTENDEE;CN=Ada;PARTSTAT=NEEDS-ACTION"),
        "{updated}"
    );
}

#[tokio::test]
async fn an_invitation_in_someone_elses_name_is_flagged_and_strangers_cannot_answer() {
    let setup = Setup::new().await;
    let message = setup
        .receive_imip(
            "mallory@example.invalid",
            "Spoofed",
            "REQUEST",
            &event(Some("REQUEST"), 0, "olga@example.invalid", "")
                .replace("ada@example.invalid", "eve@example.invalid"),
        )
        .await;
    let invitation = setup.invitation(message).await;
    assert!(invitation.sender_mismatch);
    assert_eq!(invitation.me, None);
    let refused = setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await;
    assert!(matches!(refused, Err(Error::Invitation(_))), "{refused:?}");
    assert_eq!(setup.objects(), Vec::<String>::new());
    let plain = setup
        .receive(
            b"From: a@example.invalid\r\nSubject: Plain\r\n\r\nNo invitation.\r\n",
            "Plain",
        )
        .await;
    assert_eq!(setup.engine.invitation(plain, 0).await.expect("read"), None);
}

#[tokio::test]
async fn line_breaks_in_the_summary_or_the_organizers_name_stay_out_of_the_reply_headers() {
    let setup = Setup::new().await;
    let calendar = event(Some("REQUEST"), 0, "olga@example.invalid", "")
        .replace(
            "SUMMARY:Planning",
            "SUMMARY:Planning\\nBcc: eve@example.invalid\\r\\nX-Evil: 1",
        )
        .replace(
            "ORGANIZER;CN=Olga:",
            "ORGANIZER;CN=\"Olga^nBcc: mallory@example.invalid\":",
        );
    let message = setup
        .receive_imip("olga@example.invalid", "Injection", "REQUEST", &calendar)
        .await;
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await
        .expect("accept");
    setup.engine.sync(&work()).await.expect("send");
    let sent = setup.mail.sent_mail();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].recipients, ["olga@example.invalid"]);
    let headers = sent[0]
        .raw
        .split("\r\n\r\n")
        .next()
        .expect("headers")
        .to_owned();
    let names: Vec<&str> = headers
        .lines()
        .filter(|line| !line.starts_with([' ', '\t']))
        .filter_map(|line| line.split_once(':').map(|(name, _)| name))
        .collect();
    assert!(
        !names
            .iter()
            .any(|name| name.eq_ignore_ascii_case("bcc") || name.eq_ignore_ascii_case("x-evil")),
        "{headers}"
    );
}

#[tokio::test]
async fn an_invitation_from_someone_else_cannot_take_over_an_event_by_its_uid() {
    let setup = Setup::new().await;
    let href = setup.dav.put(
        &setup.calendar,
        "planning.ics",
        &event(None, 1, "olga@example.invalid", ""),
    );
    let hijack = event(Some("REQUEST"), 5, "mallory@example.invalid", "")
        .replace("Room 1", "Somewhere else");
    let message = setup
        .receive_imip("mallory@example.invalid", "Hijack", "REQUEST", &hijack)
        .await;
    let refused = setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await;
    assert!(matches!(refused, Err(Error::Invitation(_))), "{refused:?}");
    let kept = setup.dav.data(&href).expect("still there");
    assert!(
        kept.contains("Room 1") && !kept.contains("mallory"),
        "{kept}"
    );
    setup.engine.sync(&work()).await.expect("sync");
    assert!(setup.mail.sent_mail().is_empty(), "no reply was queued");
}

#[tokio::test]
async fn the_organizer_is_recognized_whatever_the_case_name_or_sent_by() {
    let setup = Setup::new().await;
    let href = setup.dav.put(
        &setup.calendar,
        "planning.ics",
        &event(None, 1, "olga@example.invalid", ""),
    );
    let update = event(Some("REQUEST"), 2, "Olga@Example.INVALID", "").replace(
        "ORGANIZER;CN=Olga:mailto:",
        "ORGANIZER;SENT-BY=\"mailto:assistant@example.invalid\":MAILTO:",
    );
    let message = setup
        .receive_authenticated_imip("assistant@example.invalid", "Update", "REQUEST", &update)
        .await;
    // SENT-BY is the sender's word: an update from anyone but the organizer needs the override.
    assert!(setup.invitation(message).await.unverified);
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, true)
        .await
        .expect("an update from the organizer");
    let kept = setup.dav.data(&href).expect("still there");
    assert!(
        kept.contains("SEQUENCE:2") && kept.contains("PARTSTAT=ACCEPTED"),
        "{kept}"
    );
}

const WEEKLY: &str = "RRULE:FREQ=WEEKLY;COUNT=4\r\n";

#[tokio::test]
async fn one_occurrence_of_a_recurring_invitation_is_answered_from_the_calendar() {
    let setup = Setup::new().await;
    let href = setup.dav.put(
        &setup.calendar,
        "planning.ics",
        &event(None, 1, "olga@example.invalid", WEEKLY),
    );
    setup.sync().await;
    let (event, second) = setup.occurrence(1).await;
    let details = setup
        .engine
        .event_details(event, Some(second))
        .await
        .expect("details");
    assert!(details.recurring);
    assert_eq!(details.my_participation, Some(Participation::NeedsAction));
    assert!(details.locked.is_some(), "only Olga changes her event");

    setup
        .engine
        .respond_to_event(event, Some(second), InvitationResponse::Decline)
        .await
        .expect("decline one");
    // The copy: an override for that occurrence with the answer; the series still open.
    let copy = setup.dav.data(&href).expect("copy");
    assert_eq!(copy.matches("BEGIN:VEVENT").count(), 2, "{copy}");
    assert!(copy.contains("RECURRENCE-ID:"), "{copy}");
    assert!(copy.contains("PARTSTAT=DECLINED"), "{copy}");
    assert!(copy.contains("PARTSTAT=NEEDS-ACTION"), "{copy}");

    // The reply names the occurrence.
    setup.engine.sync(&work()).await.expect("send");
    let sent = setup.mail.sent_mail();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].raw.contains("Subject: Declined: Planning"),
        "{}",
        sent[0].raw
    );
    let parts = hermod_mime::calendar_parts(sent[0].raw.as_bytes());
    let reply = &parts[0].text;
    assert!(reply.contains("RECURRENCE-ID:"), "{reply}");
    assert_eq!(reply.matches("BEGIN:VEVENT").count(), 1, "{reply}");
    assert!(!reply.contains("RRULE"), "{reply}");
    assert!(reply.contains("PARTSTAT=DECLINED"), "{reply}");
}

#[tokio::test]
async fn an_invitation_to_one_occurrence_of_a_stored_series_becomes_its_override() {
    let setup = Setup::new().await;
    let href = setup.dav.put(
        &setup.calendar,
        "planning.ics",
        &event(None, 1, "olga@example.invalid", WEEKLY),
    );
    let day = day();
    let occurrence = event(
        Some("REQUEST"),
        2,
        "olga@example.invalid",
        &format!("RECURRENCE-ID:{day}T100000Z\r\n"),
    )
    .replace("LOCATION:Room 1", "LOCATION:Room 9");
    let message = setup
        .receive_authenticated_imip(
            "olga@example.invalid",
            "Moved: Planning",
            "REQUEST",
            &occurrence,
        )
        .await;
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await
        .expect("accept the occurrence");
    let copy = setup.dav.data(&href).expect("copy");
    assert_eq!(copy.matches("BEGIN:VEVENT").count(), 2, "{copy}");
    assert!(
        copy.contains("RRULE:FREQ=WEEKLY"),
        "the series stays: {copy}"
    );
    assert!(copy.contains("LOCATION:Room 9"), "{copy}");
    assert!(copy.contains("PARTSTAT=ACCEPTED"), "{copy}");
}

#[tokio::test]
async fn my_event_with_attendees_is_locked_until_hermod_can_notify_them() {
    let setup = Setup::new().await;
    setup.dav.put(
        &setup.calendar,
        "mine.ics",
        &event(None, 0, "ada@example.invalid", ""),
    );
    setup.sync().await;
    let (event, _) = setup.occurrence(0).await;
    let details = setup
        .engine
        .event_details(event, None)
        .await
        .expect("details");
    assert!(
        details
            .locked
            .as_deref()
            .is_some_and(|reason| reason.contains("attendees")),
        "{details:?}"
    );
    assert_eq!(details.attendees.len(), 2);
    let refused = setup
        .engine
        .update_event(event, None, &details.draft)
        .await
        .unwrap_err();
    assert!(matches!(refused, Error::DavChange(_)), "{refused}");
    // Deleting it would not tell them either.
    let refused = setup.engine.delete_event(event).await.unwrap_err();
    assert!(
        matches!(&refused, Error::DavChange(reason) if reason.contains("cancellation")),
        "{refused}"
    );
    assert!(setup.engine.event(event).await.is_ok());
}

/// ORGANIZER and ATTENDEE are the sender's word, and so is `From`: a cancellation, an update or
/// an answer that would change a stored event acts only if its `From` is that person and the
/// domain is authenticated; otherwise only with the user's explicit override.
#[tokio::test]
async fn changes_to_a_stored_event_need_a_verified_sender_or_an_override() {
    let setup = Setup::new().await;
    let href = setup.dav.put(
        &setup.calendar,
        "planning.ics",
        &event(None, 1, "olga@example.invalid", ""),
    );
    let cancel = event(
        Some("CANCEL"),
        2,
        "olga@example.invalid",
        "STATUS:CANCELLED\r\n",
    );
    // Olga's address, unauthenticated; and a co-attendee whose own domain is authenticated.
    let unauthenticated = setup
        .receive_imip("olga@example.invalid", "Unauthenticated", "CANCEL", &cancel)
        .await;
    let coattendee = setup
        .receive_authenticated_imip("bob@example.invalid", "Bob cancels", "CANCEL", &cancel)
        .await;
    let moved =
        event(Some("REQUEST"), 3, "olga@example.invalid", "").replace("Room 1", "Somewhere else");
    let update = setup
        .receive_imip("olga@example.invalid", "Moved", "REQUEST", &moved)
        .await;
    for message in [unauthenticated, coattendee, update] {
        assert!(setup.invitation(message).await.unverified);
    }
    for message in [unauthenticated, coattendee] {
        let refused = setup
            .engine
            .apply_cancellation(message, CancelAction::Remove, false)
            .await;
        assert!(
            matches!(&refused, Err(Error::Invitation(reason)) if reason.contains("can't verify")),
            "{refused:?}"
        );
    }
    let refused = setup
        .engine
        .respond_to_invitation(update, InvitationResponse::Accept, None, false)
        .await;
    assert!(matches!(refused, Err(Error::Invitation(_))), "{refused:?}");
    setup.replay().await;
    let kept = setup.dav.data(&href).expect("still there");
    assert!(
        kept.contains("Room 1") && !kept.contains("CANCELLED"),
        "{kept}"
    );

    // The user's deliberate override.
    setup
        .engine
        .apply_cancellation(unauthenticated, CancelAction::MarkCancelled, true)
        .await
        .expect("overridden");
    setup.replay().await;
    assert!(setup.objects()[0].contains("STATUS:CANCELLED"));
}

#[tokio::test]
async fn a_forged_reply_does_not_change_an_attendees_answer_on_its_own() {
    let setup = Setup::new().await;
    let href = setup.dav.put(
        &setup.calendar,
        "mine.ics",
        &event(None, 0, "ada@example.invalid", ""),
    );
    let day = day();
    let reply = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REPLY\r\n\
         BEGIN:VEVENT\r\nUID:planning-1\r\nSEQUENCE:0\r\nDTSTAMP:20260102T000000Z\r\n\
         DTSTART:{day}T100000Z\r\nORGANIZER:mailto:ada@example.invalid\r\n\
         ATTENDEE;PARTSTAT=DECLINED:mailto:bob@example.invalid\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let message = setup
        .receive_imip("bob@example.invalid", "Declined", "REPLY", &reply)
        .await;
    assert!(setup.invitation(message).await.unverified);
    let refused = setup.engine.apply_reply(message, false).await;
    assert!(matches!(refused, Err(Error::Invitation(_))), "{refused:?}");
    setup.replay().await;
    let kept = setup.dav.data(&href).expect("still there");
    assert!(!kept.contains("DECLINED"), "{kept}");
}
