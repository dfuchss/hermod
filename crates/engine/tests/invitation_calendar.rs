//! The calendar a mail account's invitations are answered into, against the fake IMAP/SMTP and
//! DAV servers: the account's calendar takes a new event (the calendar the user picks while
//! answering still wins), it falls back to the default calendar when the calendar is switched
//! off or gone (without failing), a declined invitation still adds nothing, only a synced and
//! writable calendar can be chosen, and the choice is kept in the accounts file by URL.

use chrono::Datelike;
use hermod_engine::fake::{FakeConnector, FakeDavServer, FakeServer, QRESYNC};
use hermod_engine::{
    AccountConfig, AccountId, CalendarId, Config, ConnectionSecurity, DavAccountConfig,
    DavCollectionKind, DavCollections, Engine, EngineSettings, Error, ImapServer, Incoming,
    InvitationResponse, MessageId, PasswordSource, Sender, SmtpServer,
};
use hermod_imap::SpecialUse;
use hermod_protocol::AccountCalendar;
use std::path::PathBuf;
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

fn mail_account(invitation_calendar: Option<AccountCalendar>) -> AccountConfig {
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
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar,
    }
}

/// An invitation by Olga to Ada, next year (`uid` tells the events apart).
fn invitation_mail(uid: &str) -> Vec<u8> {
    let day = format!("{}0310", chrono::Utc::now().year() + 1);
    let calendar = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Org//EN\r\nMETHOD:REQUEST\r\n\
         BEGIN:VEVENT\r\nUID:{uid}\r\nSEQUENCE:0\r\nDTSTAMP:20260101T000000Z\r\n\
         DTSTART:{day}T100000Z\r\nDTEND:{day}T110000Z\r\nSUMMARY:Planning {uid}\r\n\
         ORGANIZER;CN=Olga:mailto:olga@example.invalid\r\n\
         ATTENDEE;CN=Ada;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:ada@example.invalid\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    format!(
        "From: olga@example.invalid\r\nTo: ada@example.invalid\r\nSubject: Invitation {uid}\r\n\
         Message-ID: <{uid}@example.invalid>\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/alternative; boundary=\"b\"\r\n\r\n\
         --b\r\nContent-Type: text/plain\r\n\r\nPlease come\r\n\
         --b\r\nContent-Type: text/calendar; method=REQUEST; charset=utf-8\r\n\r\n\
         {calendar}--b--\r\n"
    )
    .into_bytes()
}

struct Setup {
    directory: TempDir,
    mail: FakeServer,
    dav: FakeDavServer,
    /// The calendars "Personal" (the first one, so the fallback) and "Projects".
    personal: String,
    projects: String,
    engine: Engine<FakeConnector>,
}

impl Setup {
    /// The accounts file starts with `chosen` as the mail account's calendar.
    async fn new(chosen: Option<AccountCalendar>) -> Self {
        let directory = TempDir::new().expect("temp dir");
        let dav = FakeDavServer::start("ada", "secret").await;
        let personal = dav.add_calendar("a-personal", "Personal", None, &["VEVENT"]);
        let projects = dav.add_calendar("b-projects", "Projects", None, &["VEVENT"]);
        let mail = FakeServer::new(QRESYNC);
        mail.add_special_mailbox("Sent", SpecialUse::Sent);
        mail.set_dav_passwords(Arc::new(Password));
        let mut config = Config::default();
        config.accounts.push(mail_account(chosen));
        config.dav.push(DavAccountConfig {
            id: cloud(),
            url: dav.url(),
            username: "ada".to_owned(),
            contacts: false,
            calendars: true,
            insecure_plain_loopback: false,
            invitations_by: hermod_engine::InvitationsBy::default(),
            collections: DavCollections::default(),
        });
        let file = directory.path().join("accounts.toml");
        config.save(&file).expect("accounts file");
        let engine = Engine::from_config_file(
            &directory.path().join("data"),
            &file,
            FakeConnector(mail.clone()),
            EngineSettings::default(),
        )
        .expect("open engine");
        engine.sync_dav(&cloud()).await.expect("DAV sync");
        Self {
            directory,
            mail,
            dav,
            personal,
            projects,
            engine,
        }
    }

    fn file(&self) -> PathBuf {
        self.directory.path().join("accounts.toml")
    }

    fn saved(&self) -> Option<AccountCalendar> {
        Config::load(&self.file())
            .expect("accounts file")
            .account(&work())
            .expect("account")
            .invitation_calendar
            .clone()
    }

    fn projects_choice(&self) -> AccountCalendar {
        AccountCalendar {
            account: "cloud".to_owned(),
            href: self.projects.clone(),
        }
    }

    async fn calendar_id(&self, name: &str) -> CalendarId {
        let calendars = self.engine.calendars().await.expect("calendars");
        let found = calendars
            .iter()
            .find(|calendar| calendar.name == name)
            .expect("calendar");
        CalendarId(found.id)
    }

    /// Delivers the invitation `uid`; returns its message.
    async fn receive(&self, uid: &str) -> MessageId {
        self.mail.deliver("INBOX", &invitation_mail(uid));
        self.engine.sync(&work()).await.expect("mail sync");
        let subject = format!("Invitation {uid}");
        let messages = self
            .engine
            .messages_named(&work(), "INBOX", 0, 100)
            .await
            .expect("messages");
        messages
            .into_iter()
            .find(|message| message.subject.as_deref() == Some(subject.as_str()))
            .map(|message| MessageId(message.id))
            .expect("delivered")
    }

    /// How many events each calendar has on the server: (Personal, Projects).
    fn events(&self) -> (usize, usize) {
        (
            self.dav.hrefs(&self.personal).len(),
            self.dav.hrefs(&self.projects).len(),
        )
    }

    async fn answer(
        &self,
        uid: &str,
        response: InvitationResponse,
        calendar: Option<CalendarId>,
    ) -> Result<(), Error> {
        let message = self.receive(uid).await;
        self.engine
            .respond_to_invitation(message, response, calendar, false)
            .await
    }
}

#[tokio::test]
async fn the_mail_accounts_calendar_takes_the_event_and_the_users_pick_still_wins() {
    let setup = Setup::new(None).await;
    // Nothing chosen: the first writable calendar, as before.
    setup
        .answer("one", InvitationResponse::Accept, None)
        .await
        .expect("accept");
    assert_eq!(setup.events(), (1, 0));

    setup
        .engine
        .set_invitation_calendar(&work(), Some(setup.projects_choice()))
        .await
        .expect("choose");
    let message = setup.receive("two").await;
    let invitation = setup
        .engine
        .invitation(message, 0)
        .await
        .expect("read")
        .expect("an invitation");
    let projects = setup.calendar_id("Projects").await;
    assert_eq!(invitation.target_calendar, Some(projects.0));
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Tentative, None, false)
        .await
        .expect("tentative");
    assert_eq!(setup.events(), (1, 1));

    // The calendar picked while answering wins over the account's.
    let personal = setup.calendar_id("Personal").await;
    setup
        .answer("three", InvitationResponse::Accept, Some(personal))
        .await
        .expect("accept");
    assert_eq!(setup.events(), (2, 1));

    // The account's calendar also wins over the global default.
    setup
        .engine
        .set_default_collection(&cloud(), DavCollectionKind::Calendar, Some(&setup.personal))
        .await
        .expect("default");
    setup
        .answer("four", InvitationResponse::Accept, None)
        .await
        .expect("accept");
    assert_eq!(setup.events(), (2, 2));

    // Cleared, the default is used again.
    setup
        .engine
        .set_invitation_calendar(&work(), None)
        .await
        .expect("clear");
    setup
        .answer("five", InvitationResponse::Accept, None)
        .await
        .expect("accept");
    assert_eq!(setup.events(), (3, 2));
    assert_eq!(setup.saved(), None);
    let text = std::fs::read_to_string(setup.file()).expect("file");
    assert!(!text.contains("invitation_calendar"), "{text}");
}

#[tokio::test]
async fn the_choice_is_kept_in_the_accounts_file_by_url() {
    let setup = Setup::new(None).await;
    setup
        .engine
        .set_invitation_calendar(&work(), Some(setup.projects_choice()))
        .await
        .expect("choose");
    let text = std::fs::read_to_string(setup.file()).expect("file");
    assert!(text.contains("[account.invitation_calendar]"), "{text}");
    let saved = setup.saved().expect("saved");
    assert_eq!(saved.account, "cloud");
    assert_eq!(
        saved.href,
        hermod_engine::collection_key(&setup.projects),
        "keyed like the collection choices"
    );
    // Read back through the engine with the server's own spelling of the URL.
    let shown = setup
        .engine
        .invitation_calendar(&work())
        .await
        .expect("read")
        .expect("chosen");
    assert_eq!(shown.account, "cloud");
    assert_eq!(
        hermod_engine::collection_key(&shown.href),
        hermod_engine::collection_key(&setup.projects)
    );
}

#[tokio::test]
async fn a_calendar_switched_off_or_gone_falls_back_to_the_default_without_failing() {
    let setup = Setup::new(None).await;
    setup
        .engine
        .set_invitation_calendar(&work(), Some(setup.projects_choice()))
        .await
        .expect("choose");
    setup
        .engine
        .set_collection_sync(
            &cloud(),
            DavCollectionKind::Calendar,
            &setup.projects,
            false,
        )
        .await
        .expect("switch off");
    let message = setup.receive("off").await;
    let invitation = setup
        .engine
        .invitation(message, 0)
        .await
        .expect("read")
        .expect("an invitation");
    assert_eq!(invitation.target_calendar, None);
    setup
        .engine
        .respond_to_invitation(message, InvitationResponse::Accept, None, false)
        .await
        .expect("accept");
    assert_eq!(setup.events(), (1, 0), "the first writable calendar");
    assert!(
        setup.saved().is_some(),
        "the choice stays for when it is on again"
    );

    // On again: the choice counts again.
    setup
        .engine
        .set_collection_sync(&cloud(), DavCollectionKind::Calendar, &setup.projects, true)
        .await
        .expect("switch on");
    setup.engine.sync_dav(&cloud()).await.expect("sync");
    setup
        .answer("on", InvitationResponse::Accept, None)
        .await
        .expect("accept");
    assert_eq!(setup.events(), (1, 1));
}

#[tokio::test]
async fn a_choice_naming_a_calendar_that_does_not_exist_is_ignored() {
    for (account, href) in [
        ("cloud", "/dav/calendars/ada/deleted/"),
        ("nobody", "/dav/calendars/ada/b-projects/"),
    ] {
        let setup = Setup::new(Some(AccountCalendar {
            account: account.to_owned(),
            href: href.to_owned(),
        }))
        .await;
        setup
            .answer("gone", InvitationResponse::Accept, None)
            .await
            .expect("accept");
        assert_eq!(setup.events(), (1, 0), "{account} {href}");
    }
}

#[tokio::test]
async fn a_declined_invitation_still_adds_nothing_and_only_the_reply_goes_out() {
    let setup = Setup::new(None).await;
    setup
        .engine
        .set_invitation_calendar(&work(), Some(setup.projects_choice()))
        .await
        .expect("choose");
    setup
        .answer("no", InvitationResponse::Decline, None)
        .await
        .expect("decline");
    assert_eq!(setup.events(), (0, 0), "a declined event is not added");
    setup.engine.sync(&work()).await.expect("send");
    assert_eq!(setup.mail.sent_mail().len(), 1, "the reply");
}

#[tokio::test]
async fn only_a_synced_writable_calendar_of_a_dav_account_can_be_chosen() {
    let setup = Setup::new(None).await;
    let read_only = setup
        .dav
        .add_calendar("c-shared", "Shared", None, &["VEVENT"]);
    setup.dav.set_read_only(&read_only, true);
    setup.engine.sync_dav(&cloud()).await.expect("sync");
    let choose = |account: &str, href: &str| {
        let calendar = AccountCalendar {
            account: account.to_owned(),
            href: href.to_owned(),
        };
        let engine = &setup.engine;
        async move {
            engine
                .set_invitation_calendar(&work(), Some(calendar))
                .await
        }
    };
    assert!(matches!(
        choose("cloud", &read_only).await,
        Err(Error::NoDefault(_))
    ));
    assert!(matches!(
        choose("cloud", "/nowhere/").await,
        Err(Error::UnknownCollection { .. })
    ));
    assert!(choose("nobody", &setup.projects).await.is_err());
    setup
        .engine
        .set_collection_sync(
            &cloud(),
            DavCollectionKind::Calendar,
            &setup.projects,
            false,
        )
        .await
        .expect("switch off");
    assert!(matches!(
        choose("cloud", &setup.projects).await,
        Err(Error::NoDefault(_))
    ));
    let unknown = setup
        .engine
        .set_invitation_calendar(&AccountId::new("nobody").expect("id"), None)
        .await;
    assert!(
        matches!(unknown, Err(Error::UnknownAccount(_))),
        "{unknown:?}"
    );
    assert_eq!(setup.saved(), None, "nothing was saved");
    choose("cloud", &setup.personal).await.expect("a good one");
    assert_eq!(
        setup.saved().map(|saved| saved.account),
        Some("cloud".to_owned())
    );
}
