//! Invitations in mail (iMIP) against the fake IMAP/SMTP and DAV servers: reading a REQUEST
//! with conflicts, accepting it (the copy PUT into the calendar, the REPLY queued in the
//! outbox), a conflict when the server's copy changed, a CANCEL applied (and refused from
//! someone else), an attendee's REPLY applied to the user's own event, and a sender that is not
//! the organizer. The organizer's side: the user's own event with attendees sends a REQUEST
//! once the server has it, an update with SEQUENCE raised, a CANCEL to removed attendees and
//! on deletion; offline changes send one mail once they land, and a change that never lands
//! sends none.

use chrono::Datelike;
use hermod_engine::fake::{FakeConnector, FakeDavServer, FakeServer, QRESYNC};
use hermod_engine::{
    AccountConfig, AccountId, AgendaQuery, BackendError, CancelAction, ConflictChoice,
    ConnectionSecurity, DavAccountConfig, Engine, EngineSettings, Error, EventDraft, EventId,
    ImapServer, Incoming, Invitation, InvitationMethod, InvitationResponse, InvitationsBy,
    MessageId, OccurrenceRef, Participation, PasswordSource, Person, Sender, SmtpServer,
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
            invitations_by: hermod_engine::InvitationsBy::default(),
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

/// A scheduling server declines for the user when their copy of an invitation goes, unless the
/// copy says SCHEDULE-AGENT=CLIENT: so it is marked before a cancelled one is removed, and only
/// then.
#[tokio::test]
async fn removing_a_cancelled_invitation_keeps_the_server_from_declining_it() {
    let setup = Setup::new().await;
    let invited = event(None, 1, "olga@example.invalid", "");
    setup.dav.put(&setup.calendar, "kept.ics", &invited);
    setup.schedules_for(&["ada@example.invalid"]).await;
    let (stored, _) = setup.occurrence(0).await;
    setup.engine.delete_event(stored).await.expect("delete");
    setup.replay().await;
    assert_eq!(setup.dav.puts(), Vec::new(), "the server may decline");

    setup.dav.put(&setup.calendar, "cancelled.ics", &invited);
    setup.sync().await;
    let cancel = setup
        .receive_authenticated_imip(
            "Olga <olga@example.invalid>",
            "Cancelled: Planning",
            "CANCEL",
            &event(Some("CANCEL"), 2, "olga@example.invalid", ""),
        )
        .await;
    setup
        .engine
        .apply_cancellation(cancel, CancelAction::Remove, false)
        .await
        .expect("remove");
    setup.replay().await;
    let puts = setup.dav.puts();
    assert_eq!(puts.len(), 1, "{puts:?}");
    // On the organizer only: an attendee's copy must leave the other attendees alone.
    assert_eq!(
        puts[0].1.matches("SCHEDULE-AGENT=CLIENT").count(),
        1,
        "{puts:?}"
    );
    assert_eq!(setup.objects(), Vec::<String>::new());
    setup.engine.sync(&work()).await.expect("send");
    assert_eq!(setup.mail.sent_mail(), Vec::new());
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
    // It stays at its time.
    let (_, answered) = setup.occurrence(1).await;
    assert_eq!(answered.start, second.start);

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

/// A person to invite.
fn invitee(name: &str, email: &str) -> Person {
    Person {
        name: Some(name.to_owned()),
        email: email.to_owned(),
    }
}

/// The calendar part of sent mail: its method and text.
fn calendar_of(mail: &hermod_engine::OutgoingMail) -> (String, String) {
    let parts = hermod_mime::calendar_parts(mail.raw.as_bytes());
    assert_eq!(parts.len(), 1, "{}", mail.raw);
    (
        parts[0].method.clone().unwrap_or_default(),
        parts[0].text.clone(),
    )
}

impl Setup {
    /// A new event's fields on 10 March next year, 10:00 to 11:00 in Berlin.
    async fn new_draft(&self, summary: &str, attendees: Vec<Person>) -> EventDraft {
        let calendar = self.engine.calendars().await.expect("calendars")[0].id;
        let year = chrono::Utc::now().year() + 1;
        EventDraft {
            calendar,
            summary: summary.to_owned(),
            location: String::new(),
            description: String::new(),
            all_day: false,
            start: format!("{year}-03-10T10:00"),
            end: format!("{year}-03-10T11:00"),
            time_zone: Some("Europe/Berlin".to_owned()),
            repeat: None,
            custom_repeat: false,
            reminder_minutes: Some(15),
            attendees,
        }
    }

    /// Replays the calendar changes, then sends the outbox; returns the mail sent by that.
    async fn land_and_send(&self) -> Vec<hermod_engine::OutgoingMail> {
        let before = self.mail.sent_mail().len();
        self.replay().await;
        self.engine.sync(&work()).await.expect("send");
        self.mail.sent_mail().split_off(before)
    }

    async fn draft_of(&self, event: EventId) -> EventDraft {
        self.engine
            .event_details(event, None)
            .await
            .expect("details")
            .draft
    }
}

impl Setup {
    /// Ada's event "Planning" with Bob invited, on the server and his invitation sent.
    async fn invited(&self) -> (EventId, Vec<hermod_engine::OutgoingMail>) {
        self.sync().await;
        let draft = self
            .new_draft("Planning", vec![invitee("Bob", "bob@example.invalid")])
            .await;
        let event = self.engine.create_event(&draft).await.expect("create");
        (event, self.land_and_send().await)
    }

    /// Bob's REPLY to SEQUENCE `sequence` of the event, received and applied.
    async fn bob_accepts(&self, event: EventId, sequence: u32) {
        let day = day();
        let uid = self.engine.event(event).await.expect("event").uid;
        let reply = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Bob//EN\r\nMETHOD:REPLY\r\n\
             BEGIN:VEVENT\r\nUID:{}\r\nSEQUENCE:{sequence}\r\n\
             DTSTAMP:20260102T000000Z\r\nDTSTART:{day}T090000Z\r\n\
             ORGANIZER:mailto:ada@example.invalid\r\n\
             ATTENDEE;CN=Bob;PARTSTAT=ACCEPTED:mailto:bob@example.invalid\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n",
            uid.expect("uid")
        );
        let message = self
            .receive_authenticated_imip(
                "Bob <bob@example.invalid>",
                "Accepted: Planning",
                "REPLY",
                &reply,
            )
            .await;
        self.engine
            .apply_reply(message, false)
            .await
            .expect("apply");
    }
}

#[tokio::test]
async fn my_new_event_with_attendees_invites_them_once_the_server_has_it() {
    let setup = Setup::new().await;
    setup.sync().await;
    let draft = setup
        .new_draft("Planning", vec![invitee("Bob", "bob@example.invalid")])
        .await;
    let plan = setup
        .engine
        .invitation_plan(None, None, Some(&draft))
        .await
        .expect("plan");
    assert_eq!(plan.invited.len(), 1);
    assert_eq!(
        plan.from.map(|from| from.email).as_deref(),
        Some("ada@example.invalid")
    );
    let (_, sent) = setup.invited().await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].recipients, ["bob@example.invalid"]);
    assert_eq!(sent[0].envelope_from, "ada@example.invalid");
    assert!(
        sent[0].raw.contains("Subject: Invitation: Planning"),
        "{}",
        sent[0].raw
    );
    let (method, request) = calendar_of(&sent[0]);
    assert_eq!(method, "REQUEST");
    assert!(request.contains("METHOD:REQUEST"), "{request}");
    assert!(request.contains("SEQUENCE:0"), "{request}");
    assert!(request.contains("mailto:ada@example.invalid"), "{request}");
    assert!(request.contains("RSVP=TRUE"), "{request}");
    assert!(
        !request.contains("VALARM"),
        "my reminder stays mine: {request}"
    );
    assert!(!request.contains("SCHEDULE-AGENT"), "{request}");
    // The server's copy keeps a scheduling server from inviting Bob a second time.
    let stored = setup.objects().pop().expect("on the server");
    assert_eq!(
        stored.matches("SCHEDULE-AGENT=CLIENT").count(),
        2,
        "{stored}"
    );
}

#[tokio::test]
async fn a_new_time_updates_everyone_and_a_new_reminder_tells_nobody() {
    let setup = Setup::new().await;
    let (event, _) = setup.invited().await;
    let mut moved = setup.draft_of(event).await;
    assert_eq!(moved.attendees.len(), 1);
    moved.start = moved.start.replace("T10:00", "T12:00");
    moved.end = moved.end.replace("T11:00", "T13:00");
    setup
        .engine
        .update_event(event, None, &moved)
        .await
        .expect("move");
    let sent = setup.land_and_send().await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0]
            .raw
            .contains("Subject: Updated invitation: Planning")
    );
    assert!(calendar_of(&sent[0]).1.contains("SEQUENCE:1"));

    // Only the reminder: nothing to tell, and SEQUENCE stays, so answers still apply.
    let mut reminder = setup.draft_of(event).await;
    reminder.reminder_minutes = Some(60);
    let plan = setup
        .engine
        .invitation_plan(Some(event), None, Some(&reminder))
        .await
        .expect("plan");
    assert!(!plan.sends(), "{plan:?}");
    setup
        .engine
        .update_event(event, None, &reminder)
        .await
        .expect("reminder");
    assert_eq!(setup.land_and_send().await, Vec::new());
    let stored = setup.objects().pop().expect("stored");
    assert!(stored.contains("SEQUENCE:1"), "{stored}");
    setup.bob_accepts(event, 1).await;
    let details = setup
        .engine
        .event_details(event, None)
        .await
        .expect("details");
    assert_eq!(details.attendees[0].participation, Participation::Accepted);
}

#[tokio::test]
async fn a_reply_sends_nothing_and_a_removed_attendee_gets_a_cancellation() {
    let setup = Setup::new().await;
    let (event, _) = setup.invited().await;
    setup.bob_accepts(event, 0).await;
    assert_eq!(setup.land_and_send().await, Vec::new());
    let details = setup
        .engine
        .event_details(event, None)
        .await
        .expect("details");
    assert_eq!(details.attendees[0].participation, Participation::Accepted);
    assert_eq!(details.locked, None);

    // Cleo instead of Bob: an invitation to her, a cancellation to him.
    let mut swapped = details.draft.clone();
    swapped.attendees = vec![invitee("Cleo", "cleo@example.invalid")];
    let plan = setup
        .engine
        .invitation_plan(Some(event), None, Some(&swapped))
        .await
        .expect("plan");
    assert_eq!(
        (plan.invited.len(), plan.updated.len(), plan.cancelled.len()),
        (1, 0, 1)
    );
    setup
        .engine
        .update_event(event, None, &swapped)
        .await
        .expect("swap");
    let sent = setup.land_and_send().await;
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[0].recipients, ["cleo@example.invalid"]);
    assert_eq!(sent[1].recipients, ["bob@example.invalid"]);
    let (method, cancel) = calendar_of(&sent[1]);
    assert_eq!(method, "CANCEL");
    assert!(
        cancel.contains("SEQUENCE:1") && !cancel.contains("cleo@"),
        "{cancel}"
    );
    assert!(!cancel.contains("STATUS:CANCELLED"), "{cancel}");
}

#[tokio::test]
async fn deleting_my_event_cancels_it_for_its_attendees_once_the_server_deleted_it() {
    let setup = Setup::new().await;
    let (event, _) = setup.invited().await;
    let plan = setup
        .engine
        .invitation_plan(Some(event), None, None)
        .await
        .expect("plan");
    assert_eq!(plan.cancelled.len(), 1);
    setup.engine.delete_event(event).await.expect("delete");
    let sent = setup.land_and_send().await;
    assert_eq!(setup.objects(), Vec::<String>::new());
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].recipients, ["bob@example.invalid"]);
    let (method, cancel) = calendar_of(&sent[0]);
    assert_eq!(method, "CANCEL");
    assert!(cancel.contains("STATUS:CANCELLED"), "{cancel}");
    assert!(cancel.contains("SEQUENCE:1"), "{cancel}");
}

#[tokio::test]
async fn offline_changes_send_one_mail_once_they_land_and_a_dropped_change_sends_none() {
    let setup = Setup::new().await;
    setup.sync().await;
    setup.dav.set_unavailable(true);
    let draft = setup
        .new_draft("Draft title", vec![invitee("Bob", "bob@example.invalid")])
        .await;
    let event = setup.engine.create_event(&draft).await.expect("create");
    let mut renamed = setup.draft_of(event).await;
    renamed.summary = "Planning".to_owned();
    setup
        .engine
        .update_event(event, None, &renamed)
        .await
        .expect("rename");
    // Offline the change waits, and so does its mail.
    let _ = setup.engine.replay_dav(&cloud()).await;
    setup.engine.sync(&work()).await.expect("mail sync");
    assert_eq!(setup.mail.sent_mail(), Vec::new());

    setup.dav.set_unavailable(false);
    let sent = setup.land_and_send().await;
    assert_eq!(sent.len(), 1, "one mail for both changes: {sent:?}");
    assert!(
        sent[0].raw.contains("Subject: Invitation: Planning"),
        "{}",
        sent[0].raw
    );
    assert!(calendar_of(&sent[0]).1.contains("SEQUENCE:0"));

    // Someone changed it on the server meanwhile: the change does not land, and taking the
    // server's copy drops its mail.
    let href = setup.dav.hrefs(&setup.calendar).pop().expect("href");
    let name = href
        .strip_prefix(&setup.calendar)
        .expect("in the calendar")
        .to_owned();
    let theirs = setup
        .dav
        .data(&href)
        .expect("data")
        .replace("SUMMARY:Planning", "SUMMARY:Their title");
    setup.dav.put(&setup.calendar, &name, &theirs);
    let mut moved = setup.draft_of(event).await;
    moved.start = moved.start.replace("T10:00", "T09:00");
    setup
        .engine
        .update_event(event, None, &moved)
        .await
        .expect("move");
    assert_eq!(setup.land_and_send().await, Vec::new());
    let conflicts = setup.engine.dav_conflicts().await.expect("conflicts");
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    setup
        .engine
        .resolve_dav_conflict(conflicts[0].id, ConflictChoice::TakeTheirs)
        .await
        .expect("take theirs");
    assert_eq!(setup.land_and_send().await, Vec::new());
}

#[tokio::test]
async fn an_event_i_was_invited_to_never_sends_requests_or_cancellations() {
    let setup = Setup::new().await;
    setup.dav.put(
        &setup.calendar,
        "theirs.ics",
        &event(None, 0, "olga@example.invalid", ""),
    );
    setup.sync().await;
    let (event, _) = setup.occurrence(0).await;
    let details = setup
        .engine
        .event_details(event, None)
        .await
        .expect("details");
    assert!(details.locked.is_some());
    let refused = setup
        .engine
        .update_event(event, None, &details.draft)
        .await
        .unwrap_err();
    assert!(matches!(refused, Error::DavChange(_)), "{refused}");
    let plan = setup
        .engine
        .invitation_plan(Some(event), None, None)
        .await
        .expect("plan");
    assert!(!plan.sends(), "{plan:?}");
    setup.engine.delete_event(event).await.expect("delete");
    assert_eq!(setup.land_and_send().await, Vec::new());
    assert_eq!(setup.objects(), Vec::<String>::new());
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

impl Setup {
    /// From now on the server schedules for the calendar `addresses`; the next sync finds
    /// that out.
    async fn schedules_for(&self, addresses: &[&str]) {
        self.dav.set_auto_schedule(true);
        self.dav.set_calendar_addresses(addresses);
        self.sync().await;
    }

    /// From now on invitations and answers of the calendar account are sent `by`.
    async fn choose(&self, by: InvitationsBy) {
        let mut account = self.engine.config().dav[0].clone();
        account.invitations_by = by;
        self.engine
            .update_dav_account(account)
            .await
            .expect("choose who sends");
    }

    /// Olga's invitation to "Planning" in the inbox.
    async fn invited_by_olga(&self) -> MessageId {
        self.receive_imip(
            "olga@example.invalid",
            "Invitation",
            "REQUEST",
            &event(Some("REQUEST"), 0, "olga@example.invalid", ""),
        )
        .await
    }

    /// My copy of Olga's "Planning" on the server.
    fn my_copy(&self) -> String {
        self.objects()
            .into_iter()
            .find(|object| object.contains("planning-1"))
            .expect("my copy in the calendar")
    }

    /// The server's name of the stored event (its href in the calendar).
    async fn name_of(&self, event: EventId) -> String {
        let href = self.engine.event(event).await.expect("event").remote_id;
        href.strip_prefix(&self.calendar)
            .expect("in the calendar")
            .to_owned()
    }

    /// The event's object on the server.
    async fn server_copy(&self, event: EventId) -> String {
        let href = self.engine.event(event).await.expect("event").remote_id;
        self.dav.data(&href).expect("on the server")
    }
}

#[tokio::test]
async fn changes_to_an_event_with_attendees_never_go_along_with_a_move() {
    let setup = Setup::new().await;
    setup.dav.add_calendar("work", "Work", None, &["VEVENT"]);
    let (event, _) = setup.invited().await;
    let mut moved = setup.draft_of(event).await;
    let other = setup
        .engine
        .calendars()
        .await
        .expect("calendars")
        .into_iter()
        .find(|calendar| calendar.id != moved.calendar)
        .expect("the other calendar")
        .id;
    moved.summary = "Planning, moved".to_owned();
    moved.calendar = other;
    let refused = setup
        .engine
        .update_event(event, None, &moved)
        .await
        .unwrap_err();
    assert!(matches!(refused, Error::DavChange(_)), "{refused}");
    assert_eq!(setup.land_and_send().await, Vec::new());
    assert!(
        setup
            .server_copy(event)
            .await
            .contains("SUMMARY:Planning\r\n")
    );

    // Adding someone on the way is refused just the same, before anything is saved.
    let plain = setup
        .engine
        .create_event(&setup.new_draft("Alone", Vec::new()).await)
        .await
        .expect("create");
    setup.land_and_send().await;
    let mut invited = setup.draft_of(plain).await;
    invited.attendees = vec![invitee("Dora", "dora@example.invalid")];
    invited.calendar = other;
    let refused = setup
        .engine
        .update_event(plain, None, &invited)
        .await
        .unwrap_err();
    assert!(matches!(refused, Error::DavChange(_)), "{refused}");
    assert_eq!(setup.land_and_send().await, Vec::new());
    assert!(!setup.server_copy(plain).await.contains("dora@"));
}

#[tokio::test]
async fn a_cancellation_of_my_own_event_is_never_applied() {
    let setup = Setup::new().await;
    let (event, _) = setup.invited().await;
    let uid = setup.engine.event(event).await.expect("event").uid;
    let day = day();
    // What the Sent folder keeps of a cancellation Hermod mailed to a removed attendee (or one
    // forged in my name).
    let cancel = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Hermod//EN\r\nMETHOD:CANCEL\r\n\
         BEGIN:VEVENT\r\nUID:{}\r\nSEQUENCE:1\r\nDTSTAMP:20260102T000000Z\r\n\
         DTSTART:{day}T090000Z\r\nORGANIZER:mailto:ada@example.invalid\r\n\
         ATTENDEE:mailto:bob@example.invalid\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        uid.expect("uid")
    );
    let message = setup
        .receive_authenticated_imip(
            "Ada Lovelace <ada@example.invalid>",
            "Cancelled: Planning",
            "CANCEL",
            &cancel,
        )
        .await;
    for action in [CancelAction::Remove, CancelAction::MarkCancelled] {
        let refused = setup.engine.apply_cancellation(message, action, true).await;
        assert!(matches!(refused, Err(Error::Invitation(_))), "{refused:?}");
    }
    assert_eq!(setup.land_and_send().await, Vec::new());
    assert!(!setup.server_copy(event).await.contains("CANCELLED"));
}

#[tokio::test]
async fn a_change_the_server_fails_on_does_not_hold_back_the_mail_of_another() {
    let setup = Setup::new().await;
    let (failing, _) = setup.invited().await;
    let href = format!("{}{}", setup.calendar, setup.name_of(failing).await);
    setup
        .dav
        .fail_changes(&href, http::StatusCode::INTERNAL_SERVER_ERROR);
    let mut moved = setup.draft_of(failing).await;
    moved.start = moved.start.replace("T10:00", "T12:00");
    moved.end = moved.end.replace("T11:00", "T13:00");
    setup
        .engine
        .update_event(failing, None, &moved)
        .await
        .expect("move");
    let before = setup.mail.sent_mail().len();
    let draft = setup
        .new_draft("Review", vec![invitee("Bob", "bob@example.invalid")])
        .await;
    setup.engine.create_event(&draft).await.expect("create");
    // No mail sync: saving the event sends its invitation.
    for _ in 0..200 {
        if setup.mail.sent_mail().len() > before {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let sent = setup.mail.sent_mail().split_off(before);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0].raw.contains("Subject: Invitation: Review"),
        "{}",
        sent[0].raw
    );
}

#[tokio::test]
async fn a_change_whose_answer_was_lost_counts_as_done_and_its_mail_goes() {
    let setup = Setup::new().await;
    let (event, _) = setup.invited().await;
    let mut moved = setup.draft_of(event).await;
    moved.start = moved.start.replace("T10:00", "T12:00");
    moved.end = moved.end.replace("T11:00", "T13:00");
    // Offline, so that the change cannot land before the server's copy changes.
    setup.dav.set_unavailable(true);
    setup
        .engine
        .update_event(event, None, &moved)
        .await
        .expect("move");
    // The server took the change, but the answer never came: it has the text (with its own
    // time stamp and scheduling status, folded its way) under a new ETag.
    let sent = setup.engine.event(event).await.expect("event").ical;
    let kept = sent
        .replace("DTSTAMP:", "DTSTAMP:20991231T000000Z\r\nX-OLD-DTSTAMP:")
        .replace("ATTENDEE;", "ATTENDEE;SCHEDULE-STATUS=1.2;");
    let name = setup.name_of(event).await;
    setup.dav.put(&setup.calendar, &name, &kept);
    setup.dav.set_unavailable(false);
    let mail = setup.land_and_send().await;
    assert_eq!(
        setup.engine.dav_conflicts().await.expect("conflicts"),
        Vec::new()
    );
    assert_eq!(mail.len(), 1, "{mail:?}");
    assert!(calendar_of(&mail[0]).1.contains("SEQUENCE:1"));
}

#[tokio::test]
async fn keeping_my_change_over_a_newer_server_copy_raises_the_sequence_past_it() {
    let setup = Setup::new().await;
    let (event, _) = setup.invited().await;
    let mut moved = setup.draft_of(event).await;
    moved.start = moved.start.replace("T10:00", "T12:00");
    moved.end = moved.end.replace("T11:00", "T13:00");
    // Offline, so that the change cannot land before the server's copy changes.
    setup.dav.set_unavailable(true);
    setup
        .engine
        .update_event(event, None, &moved)
        .await
        .expect("move");
    // Another app changed it meanwhile and raised its SEQUENCE to 5.
    let theirs = setup
        .server_copy(event)
        .await
        .replace("SEQUENCE:0", "SEQUENCE:5")
        .replace("SUMMARY:Planning", "SUMMARY:Their title");
    let name = setup.name_of(event).await;
    setup.dav.put(&setup.calendar, &name, &theirs);
    setup.dav.set_unavailable(false);
    assert_eq!(setup.land_and_send().await, Vec::new());
    let conflicts = setup.engine.dav_conflicts().await.expect("conflicts");
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    setup
        .engine
        .resolve_dav_conflict(conflicts[0].id, ConflictChoice::KeepMine)
        .await
        .expect("keep mine");
    let mail = setup.land_and_send().await;
    assert_eq!(mail.len(), 1, "{mail:?}");
    let (_, update) = calendar_of(&mail[0]);
    assert!(update.contains("SEQUENCE:6"), "{update}");
    assert!(setup.server_copy(event).await.contains("SEQUENCE:6"));
}

#[tokio::test]
async fn a_scheduling_server_tells_the_attendees_and_hermod_mails_nothing() {
    let setup = Setup::new().await;
    setup.schedules_for(&["ada@example.invalid"]).await;
    let draft = setup
        .new_draft("Planning", vec![invitee("Bob", "bob@example.invalid")])
        .await;
    let plan = setup
        .engine
        .invitation_plan(None, None, Some(&draft))
        .await
        .expect("plan");
    assert!(plan.by_server && plan.sends(), "{plan:?}");
    assert_eq!(plan.from, None);
    let event = setup.engine.create_event(&draft).await.expect("create");
    assert_eq!(setup.land_and_send().await, Vec::new());
    let stored = setup.server_copy(event).await;
    assert!(stored.contains("mailto:bob@example.invalid"), "{stored}");
    assert!(
        !stored.contains("SCHEDULE-AGENT"),
        "the server schedules: {stored}"
    );

    let mut moved = setup.draft_of(event).await;
    moved.start = moved.start.replace("T10:00", "T12:00");
    moved.end = moved.end.replace("T11:00", "T13:00");
    setup
        .engine
        .update_event(event, None, &moved)
        .await
        .expect("move");
    assert_eq!(setup.land_and_send().await, Vec::new());
    assert!(setup.server_copy(event).await.contains("SEQUENCE:1"));

    let plan = setup
        .engine
        .invitation_plan(Some(event), None, None)
        .await
        .expect("plan");
    assert!(plan.by_server && plan.cancelled.len() == 1, "{plan:?}");
    setup.engine.delete_event(event).await.expect("delete");
    assert_eq!(setup.land_and_send().await, Vec::new());
}

#[tokio::test]
async fn an_event_hermod_mailed_for_stays_hermods_once_the_server_schedules() {
    let setup = Setup::new().await;
    let (event, sent) = setup.invited().await;
    assert_eq!(sent.len(), 1);
    setup.schedules_for(&["ada@example.invalid"]).await;
    // Its copy on the server says SCHEDULE-AGENT=CLIENT: the server would tell nobody of a
    // change or a removal, so Hermod still does.
    let mut swapped = setup.draft_of(event).await;
    swapped.attendees = vec![invitee("Cleo", "cleo@example.invalid")];
    let plan = setup
        .engine
        .invitation_plan(Some(event), None, Some(&swapped))
        .await
        .expect("plan");
    assert!(!plan.by_server, "{plan:?}");
    setup
        .engine
        .update_event(event, None, &swapped)
        .await
        .expect("swap");
    let sent = setup.land_and_send().await;
    assert_eq!(sent.len(), 2, "Cleo invited, Bob told he is out: {sent:?}");
    assert_eq!(calendar_of(&sent[1]).0, "CANCEL");
    let copy = setup.server_copy(event).await;
    assert_eq!(copy.matches("SCHEDULE-AGENT=CLIENT").count(), 2, "{copy}");

    // A change still waiting (offline) when the event is deleted: the cancellation goes.
    setup.dav.set_unavailable(true);
    let mut renamed = setup.draft_of(event).await;
    renamed.summary = "Planning, renamed".to_owned();
    setup
        .engine
        .update_event(event, None, &renamed)
        .await
        .expect("rename");
    let plan = setup
        .engine
        .invitation_plan(Some(event), None, None)
        .await
        .expect("plan");
    assert!(!plan.by_server && plan.cancelled.len() == 1, "{plan:?}");
    setup.engine.delete_event(event).await.expect("delete");
    setup.dav.set_unavailable(false);
    let sent = setup.land_and_send().await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].recipients, ["cleo@example.invalid"]);
    assert_eq!(calendar_of(&sent[0]).0, "CANCEL");
}

#[tokio::test]
async fn a_scheduling_server_that_does_not_know_my_address_leaves_it_to_hermod() {
    let setup = Setup::new().await;
    setup.schedules_for(&["someone-else@example.invalid"]).await;
    let draft = setup
        .new_draft("Planning", vec![invitee("Bob", "bob@example.invalid")])
        .await;
    let plan = setup
        .engine
        .invitation_plan(None, None, Some(&draft))
        .await
        .expect("plan");
    assert!(!plan.by_server && plan.organizer_unknown, "{plan:?}");
    let event = setup.engine.create_event(&draft).await.expect("create");
    let sent = setup.land_and_send().await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        setup
            .server_copy(event)
            .await
            .contains("SCHEDULE-AGENT=CLIENT")
    );
}

#[tokio::test]
async fn keeping_my_change_on_a_scheduling_server_raises_the_sequence_too() {
    let setup = Setup::new().await;
    setup.schedules_for(&["ada@example.invalid"]).await;
    let draft = setup
        .new_draft("Planning", vec![invitee("Bob", "bob@example.invalid")])
        .await;
    let event = setup.engine.create_event(&draft).await.expect("create");
    setup.land_and_send().await;
    let mut moved = setup.draft_of(event).await;
    moved.start = moved.start.replace("T10:00", "T12:00");
    moved.end = moved.end.replace("T11:00", "T13:00");
    // Offline, so that the change cannot land before the server's copy changes.
    setup.dav.set_unavailable(true);
    setup
        .engine
        .update_event(event, None, &moved)
        .await
        .expect("move");
    let theirs = setup
        .server_copy(event)
        .await
        .replace("SEQUENCE:0", "SEQUENCE:5")
        .replace("SUMMARY:Planning", "SUMMARY:Their title");
    let name = setup.name_of(event).await;
    setup.dav.put(&setup.calendar, &name, &theirs);
    setup.dav.set_unavailable(false);
    assert_eq!(setup.land_and_send().await, Vec::new());
    let conflicts = setup.engine.dav_conflicts().await.expect("conflicts");
    assert_eq!(conflicts.len(), 1, "{conflicts:?}");
    setup
        .engine
        .resolve_dav_conflict(conflicts[0].id, ConflictChoice::KeepMine)
        .await
        .expect("keep mine");
    assert_eq!(setup.land_and_send().await, Vec::new());
    assert!(setup.server_copy(event).await.contains("SEQUENCE:6"));
}

#[tokio::test]
async fn on_a_scheduling_server_the_server_sends_my_answer() {
    let setup = Setup::new().await;
    setup.schedules_for(&["ada@example.invalid"]).await;
    let message = setup.invited_by_olga().await;
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await
        .expect("accept");
    let copy = setup.my_copy();
    assert!(copy.contains("PARTSTAT=ACCEPTED"), "{copy}");
    assert!(
        !copy.contains("SCHEDULE-AGENT"),
        "the server replies: {copy}"
    );
    setup.engine.sync(&work()).await.expect("send");
    assert_eq!(setup.mail.sent_mail(), Vec::new());
}

/// The PUTs of my copy of Olga's "Planning", in order.
fn puts_of_planning(setup: &Setup) -> Vec<String> {
    setup
        .dav
        .puts()
        .into_iter()
        .map(|(_, body)| body)
        .filter(|body| body.contains("planning-1"))
        .collect()
}

#[tokio::test]
async fn a_new_copy_for_the_server_goes_in_unanswered_first_so_that_it_replies_once() {
    let setup = Setup::new().await;
    setup.schedules_for(&["ada@example.invalid"]).await;
    let message = setup.invited_by_olga().await;
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Tentative, None, false)
        .await
        .expect("tentative");
    // Created unanswered (no reply from any server), then answered: the change is what a
    // scheduling server replies to.
    let puts = puts_of_planning(&setup);
    assert_eq!(puts.len(), 2, "{puts:?}");
    assert!(
        puts[0].contains("PARTSTAT=NEEDS-ACTION:mailto:ada@"),
        "{}",
        puts[0]
    );
    assert!(puts[1].contains("PARTSTAT=TENTATIVE"), "{}", puts[1]);
    assert!(puts.iter().all(|put| !put.contains("SCHEDULE-AGENT")));
    setup.engine.sync(&work()).await.expect("send");
    assert_eq!(setup.mail.sent_mail(), Vec::new());

    // A copy that is there already is simply answered.
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await
        .expect("accept");
    let puts = puts_of_planning(&setup);
    assert_eq!(puts.len(), 3, "{puts:?}");
    assert!(puts[2].contains("PARTSTAT=ACCEPTED"), "{}", puts[2]);
    setup.engine.sync(&work()).await.expect("send");
    assert_eq!(setup.mail.sent_mail(), Vec::new());
}

/// Accepting Olga's invitation on a scheduling server whose second PUT (the answer on the new
/// unanswered copy) breaks off: refused with a clear text, the unanswered copy kept.
async fn accept_breaks_off_after_the_copy(setup: &Setup) -> MessageId {
    setup.schedules_for(&["ada@example.invalid"]).await;
    let message = setup.invited_by_olga().await;
    setup.dav.fail_put_after(1);
    let refused = setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await
        .expect_err("the answer did not go");
    assert_eq!(
        refused.to_string(),
        "The event is in your calendar, but your answer was not sent. Answer again."
    );
    assert!(
        setup
            .my_copy()
            .contains("PARTSTAT=NEEDS-ACTION:mailto:ada@")
    );
    message
}

/// Answering again after the break: one more PUT, which answers the kept copy, and no mail.
async fn answers_the_kept_copy_once(setup: &Setup, message: MessageId) {
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await
        .expect("accept again");
    let puts = puts_of_planning(setup);
    assert_eq!(puts.len(), 3, "created, broke off, answered: {puts:?}");
    assert!(puts[2].contains("PARTSTAT=ACCEPTED"), "{}", puts[2]);
    assert!(setup.my_copy().contains("PARTSTAT=ACCEPTED"));
    setup.engine.sync(&work()).await.expect("send");
    assert_eq!(setup.mail.sent_mail(), Vec::new());
}

#[tokio::test]
async fn an_answer_that_broke_off_after_the_copy_is_answered_again_before_a_sync() {
    let setup = Setup::new().await;
    let message = accept_breaks_off_after_the_copy(&setup).await;
    answers_the_kept_copy_once(&setup, message).await;
}

#[tokio::test]
async fn an_answer_that_broke_off_after_the_copy_is_answered_again_after_a_sync() {
    let setup = Setup::new().await;
    let message = accept_breaks_off_after_the_copy(&setup).await;
    setup.sync().await;
    answers_the_kept_copy_once(&setup, message).await;
}

#[tokio::test]
async fn a_new_copy_hermod_answers_goes_in_once_with_the_answer() {
    let setup = Setup::new().await;
    setup.sync().await;
    let message = setup.invited_by_olga().await;
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await
        .expect("accept");
    let puts = puts_of_planning(&setup);
    assert_eq!(puts.len(), 1, "{puts:?}");
    assert!(puts[0].contains("SCHEDULE-AGENT=CLIENT"), "{}", puts[0]);
    setup.engine.sync(&work()).await.expect("send");
    assert_eq!(setup.mail.sent_mail().len(), 1);
}

#[tokio::test]
async fn an_invitation_in_a_read_only_calendar_can_only_be_declined_by_mail() {
    let setup = Setup::new().await;
    setup.schedules_for(&["ada@example.invalid"]).await;
    let message = setup.invited_by_olga().await;
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await
        .expect("accept");
    setup.dav.set_read_only(&setup.calendar, true);
    setup.sync().await;
    let invitation = setup.invitation(message).await;
    assert_eq!(invitation.server_answers, Vec::<i64>::new());
    let event = EventId(invitation.stored.expect("stored").event);
    let details = setup
        .engine
        .event_details(event, None)
        .await
        .expect("details");
    assert_eq!(
        details.answered_by,
        hermod_protocol::AnswerSender::DeclineOnly
    );
    let puts = setup.dav.puts().len();
    setup
        .engine
        .respond_to_event(event, None, InvitationResponse::Tentative)
        .await
        .expect_err("read-only");
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Decline, None, false)
        .await
        .expect("decline");
    setup
        .engine
        .respond_to_event(event, None, InvitationResponse::Decline)
        .await
        .expect("decline from the calendar");
    assert_eq!(setup.dav.puts().len(), puts, "the copy stays as it is");
    assert!(setup.my_copy().contains("PARTSTAT=ACCEPTED"));
    setup.engine.sync(&work()).await.expect("send");
    let sent = setup.mail.sent_mail();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(
        sent.iter()
            .all(|mail| mail.raw.contains("Subject: Declined: Planning"))
    );
}

#[tokio::test]
async fn an_account_set_to_hermod_mails_on_a_scheduling_server() {
    let setup = Setup::new().await;
    setup.schedules_for(&["ada@example.invalid"]).await;
    setup.choose(InvitationsBy::Hermod).await;
    let draft = setup
        .new_draft("Review", vec![invitee("Bob", "bob@example.invalid")])
        .await;
    let plan = setup
        .engine
        .invitation_plan(None, None, Some(&draft))
        .await
        .expect("plan");
    assert!(!plan.by_server && !plan.organizer_unknown, "{plan:?}");
    let event = setup.engine.create_event(&draft).await.expect("create");
    assert_eq!(setup.land_and_send().await.len(), 1);
    assert!(
        setup
            .server_copy(event)
            .await
            .contains("SCHEDULE-AGENT=CLIENT")
    );

    let message = setup.invited_by_olga().await;
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await
        .expect("accept");
    assert!(setup.my_copy().contains("SCHEDULE-AGENT=CLIENT"));
    let before = setup.mail.sent_mail().len();
    setup.engine.sync(&work()).await.expect("send");
    let sent = setup.mail.sent_mail().split_off(before);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].recipients, ["olga@example.invalid"]);
    assert!(sent[0].raw.contains("Subject: Accepted: Planning"));
}

#[tokio::test]
async fn an_account_set_to_the_server_leaves_everything_to_it() {
    let setup = Setup::new().await;
    setup.sync().await;
    setup.choose(InvitationsBy::Server).await;
    let draft = setup
        .new_draft("Review", vec![invitee("Bob", "bob@example.invalid")])
        .await;
    let plan = setup
        .engine
        .invitation_plan(None, None, Some(&draft))
        .await
        .expect("plan");
    assert!(plan.by_server && plan.from.is_none(), "{plan:?}");
    let event = setup.engine.create_event(&draft).await.expect("create");
    assert_eq!(setup.land_and_send().await, Vec::new());
    assert!(!setup.server_copy(event).await.contains("SCHEDULE-AGENT"));

    let message = setup.invited_by_olga().await;
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await
        .expect("accept");
    assert!(!setup.my_copy().contains("SCHEDULE-AGENT"));
    setup.engine.sync(&work()).await.expect("send");
    assert_eq!(setup.mail.sent_mail(), Vec::new());

    // Declining it once it is in the calendar: the server tells Olga.
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Decline, None, false)
        .await
        .expect("decline");
    assert!(setup.my_copy().contains("PARTSTAT=DECLINED"));
    setup.engine.sync(&work()).await.expect("send");
    assert_eq!(setup.mail.sent_mail(), Vec::new());
}

#[tokio::test]
async fn declining_an_invitation_not_in_the_calendar_is_mailed_even_for_the_server() {
    let setup = Setup::new().await;
    setup.schedules_for(&["ada@example.invalid"]).await;
    let message = setup.invited_by_olga().await;
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Decline, None, false)
        .await
        .expect("decline");
    assert!(
        !setup
            .objects()
            .iter()
            .any(|object| object.contains("planning-1"))
    );
    setup.engine.sync(&work()).await.expect("send");
    let sent = setup.mail.sent_mail();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].raw.contains("Subject: Declined: Planning"));
}

#[tokio::test]
async fn without_a_calendar_to_write_an_invitation_can_only_be_declined_by_mail() {
    let setup = Setup::new().await;
    setup.dav.set_read_only(&setup.calendar, true);
    setup.sync().await;
    let message = setup.invited_by_olga().await;
    let invitation = setup.engine.invitation(message, 0).await.expect("read");
    assert_eq!(
        invitation.expect("invitation").server_answers,
        Vec::<i64>::new()
    );
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await
        .expect_err("no calendar for it");
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Decline, None, false)
        .await
        .expect("decline");
    setup.engine.sync(&work()).await.expect("send");
    let sent = setup.mail.sent_mail();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].raw.contains("Subject: Declined: Planning"));
    assert_eq!(setup.dav.puts(), Vec::new());
}

#[tokio::test]
async fn an_invitation_hermod_answered_stays_hermods_to_answer() {
    let setup = Setup::new().await;
    setup.sync().await;
    let message = setup.invited_by_olga().await;
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await
        .expect("accept");
    setup.engine.sync(&work()).await.expect("send");
    assert_eq!(setup.mail.sent_mail().len(), 1);

    setup.schedules_for(&["ada@example.invalid"]).await;
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Decline, None, false)
        .await
        .expect("decline");
    assert!(setup.my_copy().contains("SCHEDULE-AGENT=CLIENT"));
    setup.engine.sync(&work()).await.expect("send");
    let sent = setup.mail.sent_mail();
    assert_eq!(sent.len(), 2, "the server would send no reply: {sent:?}");
    assert!(sent[1].raw.contains("Subject: Declined: Planning"));
}

#[tokio::test]
async fn deleting_an_event_the_server_scheduled_marks_it_first_so_only_hermod_cancels() {
    let setup = Setup::new().await;
    setup.schedules_for(&["ada@example.invalid"]).await;
    let draft = setup
        .new_draft("Review", vec![invitee("Bob", "bob@example.invalid")])
        .await;
    let event = setup.engine.create_event(&draft).await.expect("create");
    assert_eq!(setup.land_and_send().await, Vec::new());
    let name = setup.name_of(event).await;
    assert!(!setup.server_copy(event).await.contains("SCHEDULE-AGENT"));

    setup.choose(InvitationsBy::Hermod).await;
    let before = setup.dav.requests().len();
    setup.engine.delete_event(event).await.expect("delete");
    let sent = setup.land_and_send().await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(calendar_of(&sent[0]).0, "CANCEL");
    // The server got the marked copy before the deletion, so it sends no CANCEL of its own.
    let requests: Vec<String> = setup.dav.requests()[before..]
        .iter()
        .filter(|request| request.contains(&name))
        .cloned()
        .collect();
    let put = requests
        .iter()
        .position(|request| request.starts_with("PUT "));
    let delete = requests
        .iter()
        .position(|request| request.starts_with("DELETE "));
    assert!(
        matches!((put, delete), (Some(put), Some(delete)) if put < delete),
        "{requests:?}"
    );
}

#[tokio::test]
async fn deleting_on_a_server_known_not_to_schedule_needs_no_mark() {
    let setup = Setup::new().await;
    setup.sync().await;
    setup.choose(InvitationsBy::Server).await;
    let draft = setup
        .new_draft("Review", vec![invitee("Bob", "bob@example.invalid")])
        .await;
    let event = setup.engine.create_event(&draft).await.expect("create");
    setup.land_and_send().await;
    setup.choose(InvitationsBy::Automatic).await;
    let name = setup.name_of(event).await;
    let before = setup.dav.requests().len();
    setup.engine.delete_event(event).await.expect("delete");
    assert_eq!(setup.land_and_send().await.len(), 1);
    assert!(
        !setup.dav.requests()[before..]
            .iter()
            .any(|request| request.starts_with("PUT ") && request.contains(&name))
    );
}

#[tokio::test]
async fn a_deletion_cut_off_after_the_marked_copy_went_finishes_without_a_conflict() {
    let setup = Setup::new().await;
    setup.schedules_for(&["ada@example.invalid"]).await;
    let draft = setup
        .new_draft("Review", vec![invitee("Bob", "bob@example.invalid")])
        .await;
    let event = setup.engine.create_event(&draft).await.expect("create");
    assert_eq!(setup.land_and_send().await, Vec::new());
    setup.choose(InvitationsBy::Hermod).await;
    setup.dav.fail_next_delete();
    setup.engine.delete_event(event).await.expect("delete");
    // The marked copy is on the server; the deletion broke off (the replay ends there).
    drop(setup.engine.replay_dav(&cloud()).await);
    let sent = setup.land_and_send().await;
    assert_eq!(
        setup.engine.dav_conflicts().await.expect("conflicts"),
        Vec::new()
    );
    let all: Vec<_> = setup.mail.sent_mail();
    assert_eq!(
        all.iter()
            .filter(|mail| calendar_of(mail).0 == "CANCEL")
            .count(),
        1,
        "{sent:?}"
    );
    assert!(
        !setup
            .objects()
            .iter()
            .any(|object| object.contains("Review"))
    );
}

/// Another mailbox of mine (a calendar address of the DAV account, not of the mail account)
/// invited to my event is an attendee like any other.
#[tokio::test]
async fn my_other_calendar_address_invited_to_my_event_is_invited() {
    let setup = Setup::new().await;
    setup
        .schedules_for(&["ada@example.invalid", "ada@cal.example.invalid"])
        .await;
    setup.choose(InvitationsBy::Hermod).await;
    let draft = setup
        .new_draft("Review", vec![invitee("Ada", "ada@cal.example.invalid")])
        .await;
    let plan = setup
        .engine
        .invitation_plan(None, None, Some(&draft))
        .await
        .expect("plan");
    let invited: Vec<&str> = plan
        .invited
        .iter()
        .map(|person| person.email.as_str())
        .collect();
    assert_eq!(invited, vec!["ada@cal.example.invalid"], "{plan:?}");
    setup.engine.create_event(&draft).await.expect("create");
    let sent = setup.land_and_send().await;
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0]
            .recipients
            .iter()
            .any(|recipient| recipient == "ada@cal.example.invalid"),
        "{:?}",
        sent[0].recipients
    );
}
