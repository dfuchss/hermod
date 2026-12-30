//! Demo mode (cargo feature `demo`, started with `HERMOD_DEMO=1`): fictional accounts on the
//! engine's in-memory fake IMAP server (and one POP3 account on its fake POP3 maildrop), for
//! screenshots and trying the UI. It uses a throwaway
//! data directory and config file and a mock keyring, so the real configuration, mail store and
//! OS keyring are never read or written. Sending "succeeds" without leaving the process.
//!
//! Environment (only read in demo mode):
//! - `HERMOD_DEMO_VIEW`: what the UI shows first: `inbox` (default), `reader`, `html`,
//!   `compose`, `add-account`, `add-pop3` (the form set to POP3), `discover`,
//!   `discover-warning` and `discover-oauth` (the account search with made-up results, see
//!   `demo_discovery`), `pop3` (the POP3 account's
//!   local Inbox), `welcome` (no accounts), `outbox` (a message the SMTP
//!   server refused), the `OpenPGP` states `signed`, `unverified`, `tampered`, `encrypted`,
//!   `locked` (decrypted on request; the passphrase is `hermod-demo`), or the encrypted draft
//!   `compose-encrypted` and its `key-changed` dialog, the agenda `calendar` (in its default view, the week; or `list`, `week` or `month`),
//!   or the `invitation` card, `bulk` (three messages selected), `undo` (the first message
//!   archived, with its Undo toast), `shortcuts` (the shortcut overlay),
//!   `settings` (the settings view) or `search` (a search with filter chips). Signed and encrypted
//!   demo mail is made
//!   with real gpg in a throwaway home (see `demo_pgp`).
//! - `HERMOD_DEMO_THEME`: `light` (default) or `dark`.
//! - `HERMOD_DEMO_SITE_LOG`: a number of extra old messages in the Work account's Archive
//!   (default none), so lists and searches load in pages.
//! - `HERMOD_DEMO_WINDOW_POSITION`: `x,y` of the window (logical pixels); its size is
//!   1280×800.
//! - `HERMOD_DEMO_NOW`: the instant the demo data is made around (RFC 3339, e.g.
//!   `2026-12-09T10:00:00+01:00`) instead of the current time, for tests that must not depend
//!   on the day they run. Mail dates and events are placed relative to it, events in the
//!   local time zone (`TZ`).
//!
//! The demo DAV account syncs a fake CardDAV and CalDAV server on 127.0.0.1 (see `demo_dav`);
//! its people complete addresses in the compose window.
//!
//! Adding an account succeeds with any server and password, but for a server name ending in
//! `offline.example` (nobody answers) and the password `wrong` (the incoming server refuses it).
//!
//! Mail over 4 MB is too large to download by itself here ([`DOWNLOAD_LIMITS`]): the scans in
//! Work's Projects folder and the regatta photos in the POP3 Inbox are downloaded by hand.

use crate::demo_pgp::DemoGpg;
use hermod_dav::{CalDavBackend, CardDavBackend, Credentials, DavBackend, Transport};
use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakePopSession, FakeServer, FakeSession};
use hermod_engine::{
    AccountConfig, AccountId, Config, ConnectionSecurity, Connector, DavAccountConfig,
    DownloadLimits, Error, ImapServer, Incoming, OutgoingMail, Paths, PopServer, Sender,
    SmtpServer, secrets,
};
use hermod_imap::SpecialUse;
use hermod_protocol::{LoginFailure, LoginServer};
use mail_builder::MessageBuilder;
use mail_builder::headers::content_type::ContentType;
use mail_builder::mime::MimePart;
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

/// The demo downloads mail of up to 4 MB by itself (more than its attachments take), so that
/// its large mail (about 7 MB) shows downloading by hand without making the demo slow.
pub(crate) const DOWNLOAD_LIMITS: DownloadLimits = DownloadLimits {
    imap: 4_000_000,
    pop: 4_000_000,
};

/// Window size in demo mode (logical pixels).
const WINDOW_SIZE: (f64, f64) = (1280.0, 800.0);

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Whether the app was started in demo mode.
pub(crate) fn enabled() -> bool {
    env("HERMOD_DEMO").as_deref() == Some("1")
}

/// The view the UI opens first (`HERMOD_DEMO_VIEW`).
pub(crate) fn view() -> String {
    env("HERMOD_DEMO_VIEW").unwrap_or_else(|| "inbox".to_owned())
}

/// Hands out sessions on one fake server per account; accounts added in the demo get an
/// empty server of their own.
pub(crate) struct DemoConnector {
    servers: Mutex<HashMap<String, FakeServer>>,
    /// The fake DAV server of the demo DAV account, kept running.
    _dav: Option<hermod_dav::fake::FakeDavServer>,
}

/// A backend for the demo DAV server, logging in with the password from the mock keyring,
/// where the demo setup put it.
fn demo_dav_backend<K: hermod_dav::Kind>(
    account: &DavAccountConfig,
) -> Result<DavBackend<K>, Error> {
    let credentials = Credentials {
        username: account.username.clone(),
        password: secrets::load_password(&account.id)?.unwrap_or_default(),
    };
    Ok(DavBackend::new(
        &account.url,
        &credentials,
        Transport::PlainLoopback,
    )?)
}

impl DemoConnector {
    fn server(&self, account: &AccountConfig) -> FakeServer {
        self.servers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(account.id.to_string())
            .or_insert_with(|| FakeServer::new(CONDSTORE_MOVE_UIDPLUS))
            .clone()
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "the fake answers from memory, but implements the async connector trait"
)]
impl Connector for DemoConnector {
    type Session = FakeSession;
    type Pop = FakePopSession;
    type Contacts = CardDavBackend;
    type Calendars = CalDavBackend;

    async fn connect_contacts(&self, account: &DavAccountConfig) -> Result<CardDavBackend, Error> {
        demo_dav_backend(account)
    }

    async fn connect_calendars(&self, account: &DavAccountConfig) -> Result<CalDavBackend, Error> {
        demo_dav_backend(account)
    }

    async fn connect(&self, account: &AccountConfig) -> Result<FakeSession, Error> {
        Ok(self.server(account).session())
    }

    async fn connect_pop(&self, account: &AccountConfig) -> Result<FakePopSession, Error> {
        self.server(account).pop().connect(account).await
    }

    async fn check_login(
        &self,
        account: &AccountConfig,
        server: LoginServer,
        password: &str,
    ) -> Result<(), LoginFailure> {
        let host = match server {
            LoginServer::Incoming => account.host(),
            LoginServer::Sending => account.smtp.as_ref().map_or("", |smtp| smtp.host.as_str()),
        };
        let (refused, reason) = if host.ends_with("offline.example") {
            (false, "network error: connection refused")
        } else if server == LoginServer::Incoming && password == "wrong" {
            (true, "login failed: wrong password")
        } else {
            return Ok(());
        };
        Err(LoginFailure {
            server,
            refused,
            reason: reason.to_owned(),
        })
    }

    async fn send_mail(&self, _account: &AccountConfig, _mail: &OutgoingMail) -> Result<(), Error> {
        if view() == "outbox" {
            return Err(Error::Smtp {
                reason: "550 5.1.1 <t.okafor@larkspur.example>: Recipient address rejected"
                    .to_owned(),
                permanent: true,
            });
        }
        Ok(())
    }
}

/// What the app opens in demo mode instead of the platform directories and keyring.
pub(crate) struct DemoSetup {
    pub paths: Paths,
    pub config: Config,
    pub connector: DemoConnector,
    /// gpg on the demo's own `GnuPG` home; `None` without gpg.
    pub crypto: Option<hermod_engine::GpgBackend>,
    /// Recipient keys to pin once the engine runs (address, fingerprint).
    pub pins: Vec<(String, String)>,
}

/// Fresh demo directories under the temp directory, a mock keyring, and the seeded servers.
pub(crate) fn setup() -> Result<DemoSetup, Error> {
    let directory = std::env::temp_dir().join("hermod-demo");
    // Leftovers of an earlier run; a missing directory is fine.
    let _ = std::fs::remove_dir_all(&directory);
    keyring_core::set_default_store(keyring_core::mock::Store::new()?);
    let paths = Paths {
        config_file: directory.join("accounts.toml"),
        data_dir: directory.join("data"),
    };
    let gpg = DemoGpg::create();
    let mut servers = HashMap::new();
    let mut config = Config::default();
    let mut dav_server = None;
    if view() != "welcome" {
        let now = demo_now();
        let dav = crate::demo_dav::start(now)?;
        config.dav.push(dav.account);
        dav_server = Some(dav.server);
        for account in demo_accounts() {
            let server = FakeServer::new(CONDSTORE_MOVE_UIDPLUS);
            if account.pop3().is_some() {
                seed_pop(&server, now);
            } else {
                seed(&server, &account.id, now, gpg.as_ref());
            }
            servers.insert(account.id.to_string(), server);
            config.accounts.push(account);
        }
        config.signatures = demo_signatures();
    }
    Ok(DemoSetup {
        paths,
        config,
        connector: DemoConnector {
            servers: Mutex::new(servers),
            _dav: dav_server,
        },
        crypto: gpg.as_ref().and_then(DemoGpg::backend),
        pins: gpg
            .and_then(|gpg| gpg.ines_old_key)
            .map(|old_key| (crate::demo_pgp::INES.to_owned(), old_key))
            .into_iter()
            .collect(),
    })
}

/// Sizes and places the window and applies `HERMOD_DEMO_THEME`.
pub(crate) fn arrange_window(app: &tauri::AppHandle) {
    use tauri::{LogicalPosition, LogicalSize, Manager, Theme};
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let dark = env("HERMOD_DEMO_THEME").as_deref() == Some("dark");
    // Cosmetic only: a failure leaves the window as configured.
    let _ = window.set_theme(Some(if dark { Theme::Dark } else { Theme::Light }));
    let _ = window.set_size(LogicalSize::new(WINDOW_SIZE.0, WINDOW_SIZE.1));
    let position = env("HERMOD_DEMO_WINDOW_POSITION").and_then(|text| {
        let (x, y) = text.split_once(',')?;
        Some((x.trim().parse::<f64>().ok()?, y.trim().parse::<f64>().ok()?))
    });
    if let Some((x, y)) = position {
        let _ = window.set_position(LogicalPosition::new(x, y));
    }
}

/// The demo's "now": `HERMOD_DEMO_NOW` if set and valid, else the current time.
fn demo_now() -> i64 {
    env("HERMOD_DEMO_NOW")
        .and_then(|text| text.parse::<jiff::Timestamp>().ok())
        .map_or_else(hermod_protocol::unix_now, jiff::Timestamp::as_second)
}

fn demo_accounts() -> Vec<AccountConfig> {
    let account = |id: &str, host: &str, name: &str, email: &str| AccountConfig {
        id: AccountId::new(id).unwrap_or_else(|_| unreachable!("demo ids are not empty")),
        incoming: Incoming::Imap(ImapServer {
            host: format!("imap.{host}"),
            port: 993,
            security: ConnectionSecurity::Tls,
            username: email.to_owned(),
        }),
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
        smtp: Some(SmtpServer {
            host: format!("smtp.{host}"),
            port: 465,
            security: ConnectionSecurity::Tls,
            username: email.to_owned(),
        }),
        sender: Some(Sender {
            name: Some(name.to_owned()),
            email: email.to_owned(),
        }),
    };
    vec![
        account(
            "Work",
            "larkspur.example",
            "Robin Vale",
            "robin@larkspur.example",
        ),
        account(
            "Personal",
            "fjordmail.example",
            "Robin Vale",
            "robin.vale@fjordmail.example",
        ),
        pop_account(),
    ]
}

/// Two named signatures for the picker; no identity uses one until the user says so.
fn demo_signatures() -> Vec<hermod_protocol::Signature> {
    let signature = |id: &str, name: &str, text: &str| hermod_protocol::Signature {
        id: id.to_owned(),
        name: name.to_owned(),
        text: text.to_owned(),
    };
    vec![
        signature(
            "s1",
            "Studio",
            "Robin Vale\nLighting design · Larkspur Studio\n+44 20 7946 0000",
        ),
        signature("s2", "Short", "Robin"),
    ]
}

/// An old-style provider mailbox, fetched by POP3 into local folders.
fn pop_account() -> AccountConfig {
    let email = "robin.vale@heathermail.example";
    AccountConfig {
        id: AccountId::new("Club").unwrap_or_else(|_| unreachable!("demo ids are not empty")),
        incoming: Incoming::Pop3(PopServer {
            host: "pop.heathermail.example".to_owned(),
            port: 995,
            security: ConnectionSecurity::Tls,
            username: email.to_owned(),
            leave_on_server: true,
            delete_after_days: Some(14),
            delete_when_deleted_locally: true,
        }),
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
        smtp: Some(SmtpServer {
            host: "smtp.heathermail.example".to_owned(),
            port: 465,
            security: ConnectionSecurity::Tls,
            username: email.to_owned(),
        }),
        sender: Some(Sender {
            name: Some("Robin Vale".to_owned()),
            email: email.to_owned(),
        }),
    }
}

/// One seeded message: who sent it, what it says and how it is flagged.
struct DemoMail {
    mailbox: &'static str,
    from: (&'static str, &'static str),
    subject: &'static str,
    body: &'static str,
    minutes_ago: i64,
    seen: bool,
    flagged: bool,
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Plain,
    Newsletter,
    WithAttachments,
    /// PGP/MIME signed by the sender (green or yellow, depending on the sender's key).
    Signed,
    /// Signed, then changed: the signature is broken (red).
    Tampered,
    /// Signed by the sender, then encrypted to the board's key, whose passphrase gpg has to
    /// ask for: locked until the user clicks Decrypt (the passphrase is `hermod-demo`).
    Locked,
    /// Signed by the sender, then encrypted to Robin (RFC 3156, 6.1).
    Encrypted,
    /// An iMIP invitation (RFC 6047) to Robin, with a `text/calendar` part.
    Invitation,
    /// Markdown as Hermod's compose writes it (`text/plain`, marked as Markdown): formatted in
    /// the reader when it is Robin's own, text when only the address claims so.
    Markdown,
}

const HOUR: i64 = 60;
const DAY: i64 = 24 * HOUR;

/// Adds the mailboxes of an account and delivers its messages, oldest first (the fake server's
/// arrival order is the list order).
fn seed(server: &FakeServer, account: &AccountId, now: i64, gpg: Option<&DemoGpg>) {
    for (name, special_use) in [
        ("Archive", SpecialUse::Archive),
        ("Drafts", SpecialUse::Drafts),
        ("Junk", SpecialUse::Junk),
        ("Sent", SpecialUse::Sent),
        ("Trash", SpecialUse::Trash),
    ] {
        server.add_special_mailbox(name, special_use);
    }
    let (me, mut mails) = if account.to_string() == "Work" {
        server.add_mailbox("Projects");
        server.add_mailbox("Projects/Atlas");
        server.add_mailbox("Projects/Harbor");
        server.add_mailbox("Receipts");
        (("Robin Vale", "robin@larkspur.example"), work_mails())
    } else {
        (
            ("Robin Vale", "robin.vale@fjordmail.example"),
            personal_mails(),
        )
    };
    if account.to_string() == "Work" {
        seed_site_log(server, me, now);
        let scans = large_mail(
            ("Priya Raman", "priya.raman@ferrowpike.example"),
            me,
            "Harbor site survey scans (full resolution)",
            now - 3 * DAY * 60,
        );
        let uid = server.deliver("Projects", &scans);
        server.set_flags("Projects", uid, &["\\Seen"]);
    }
    mails.sort_by_key(|mail| std::cmp::Reverse(mail.minutes_ago));
    for mail in mails {
        let raw = build(&mail, me, now, gpg);
        let uid = server.deliver(mail.mailbox, &raw);
        let mut flags = Vec::new();
        if mail.seen {
            flags.push("\\Seen");
        }
        if mail.flagged {
            flags.push("\\Flagged");
        }
        if !flags.is_empty() {
            server.set_flags(mail.mailbox, uid, &flags);
        }
    }
}

/// Most site log entries [`seed_site_log`] makes.
const MOST_SITE_LOG_ENTRIES: i64 = 2000;

/// `HERMOD_DEMO_SITE_LOG` old, read site log entries in the Work account's Archive (none by
/// default): enough of them make the message list and search load in pages (UI tests).
fn seed_site_log(server: &FakeServer, me: (&str, &str), now: i64) {
    let count = env("HERMOD_DEMO_SITE_LOG")
        .and_then(|text| text.parse::<i64>().ok())
        .unwrap_or(0)
        .clamp(0, MOST_SITE_LOG_ENTRIES);
    for entry in 1..=count {
        let raw = MessageBuilder::new()
            .from(("Atlas site log", "site-log@larkspur.example.invalid"))
            .to(me)
            .subject(format!("Atlas site log, entry {entry}"))
            .date(now - (30 + entry) * 86_400)
            .message_id(format!("site-log-{entry}@hermod.example"))
            .text_body(format!(
                "Entry {entry}: weather dry, crew of six, no incidents."
            ))
            .write_to_vec()
            .unwrap_or_default();
        let uid = server.deliver("Archive", &raw);
        server.set_flags("Archive", uid, &["\\Seen"]);
    }
}

/// Puts the POP3 account's mail into its maildrop, oldest first; the first poll downloads it.
fn seed_pop(server: &FakeServer, now: i64) {
    let me = ("Robin Vale", "robin.vale@heathermail.example");
    let mut mails = club_mails();
    mails.sort_by_key(|mail| std::cmp::Reverse(mail.minutes_ago));
    for mail in mails {
        server.pop().deliver(&build(&mail, me, now, None));
    }
    server.pop().deliver(&large_mail(
        ("Oskar Lund", "oskar.lund@heathermail.example"),
        me,
        "Regatta photos in full resolution",
        now - 2 * DAY * 60,
    ));
}

/// A message of a few MB (an attachment of noise), over [`DOWNLOAD_LIMITS`].
fn large_mail(from: (&str, &str), to: (&str, &str), subject: &str, date: i64) -> Vec<u8> {
    // Noise does not compress: the size stays what it says.
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let noise: Vec<u8> = (0..5_000_000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect();
    MessageBuilder::new()
        .from(from)
        .to(to)
        .subject(subject)
        .date(date)
        .message_id(format!("large-{date}@hermod.example"))
        .text_body("Here they are, all of them in full resolution.")
        .attachment("application/zip", "scans.zip", noise)
        .write_to_vec()
        .unwrap_or_default()
}

fn build(mail: &DemoMail, me: (&str, &str), now: i64, gpg: Option<&DemoGpg>) -> Vec<u8> {
    // Robin wrote what is in Sent, and the draft another client left in Drafts.
    let sent_by_me = matches!(mail.mailbox, "Sent" | "Drafts");
    let (from, to) = if sent_by_me {
        (me, mail.from)
    } else {
        (mail.from, me)
    };
    let builder = MessageBuilder::new()
        .from(from)
        .to(to)
        .subject(mail.subject)
        .date(now - mail.minutes_ago * 60)
        .message_id(format!(
            "demo-{}-{}@hermod.example",
            mail.minutes_ago,
            mail.subject.len()
        ));
    let protected = gpg.and_then(|gpg| protected_body(gpg, mail, from.1));
    let builder = match (mail.kind, protected) {
        (Kind::Signed | Kind::Tampered | Kind::Encrypted | Kind::Locked, Some(body)) => {
            builder.body(MimePart::raw(body))
        }
        (Kind::Newsletter, _) => builder.body(newsletter_body(mail.body)),
        (Kind::Markdown, _) => builder.body(MimePart::raw(markdown_body(mail.body))),
        (Kind::WithAttachments, _) => builder
            .text_body(mail.body)
            .attachment("application/pdf", "Atlas-floor-plan-rev4.pdf", demo_pdf())
            .attachment("image/png", "site-photo-north.png", demo_png()),
        (Kind::Invitation, _) => builder.body(MimePart::new(
            "multipart/alternative",
            vec![
                MimePart::new("text/plain", mail.body),
                MimePart::new(
                    ContentType::new("text/calendar")
                        .attribute("method", "REQUEST")
                        .attribute("charset", "utf-8"),
                    crate::demo_dav::invitation(now, me.1),
                ),
            ],
        )),
        _ => builder.text_body(mail.body),
    };
    builder.write_to_vec().unwrap_or_default()
}

/// The body Hermod's compose writes for the Markdown `text`.
fn markdown_body(text: &str) -> Vec<u8> {
    hermod_mime::plain_body(&hermod_mime::Draft {
        body_markdown: text.to_owned(),
        ..hermod_mime::Draft::default()
    })
}

/// The PGP/MIME body of a signed, tampered or encrypted demo message, made with real gpg.
fn protected_body(gpg: &DemoGpg, mail: &DemoMail, sender: &str) -> Option<Vec<u8>> {
    let draft = hermod_mime::Draft {
        body_markdown: mail.body.to_owned(),
        ..hermod_mime::Draft::default()
    };
    let signable = hermod_mime::signable_body(&draft);
    let signature = gpg.sign(sender, &signable)?;
    let signed = hermod_mime::signed_body(&signable, &signature, "pgp-sha256");
    match mail.kind {
        Kind::Signed => Some(signed),
        // A changed time: exactly what a signature must catch.
        Kind::Tampered => Some(
            String::from_utf8(signed)
                .ok()?
                .replacen("07:00", "05:00", 1)
                .into_bytes(),
        ),
        Kind::Encrypted => Some(hermod_mime::encrypted_body(
            &gpg.encrypt(crate::demo_pgp::ROBIN[0], &signed)?,
        )),
        Kind::Locked => Some(hermod_mime::encrypted_body(
            &gpg.encrypt(crate::demo_pgp::BOARD, &signed)?,
        )),
        _ => None,
    }
}

/// A newsletter as clubs send it: text, and HTML with an inline banner (`cid:`), a remote
/// map (on a `.invalid` host: loading it fails without asking the internet) and links; the
/// GPX file of the routes attached.
fn newsletter_body(text: &str) -> MimePart<'_> {
    MimePart::new(
        "multipart/mixed",
        vec![
            MimePart::new(
                "multipart/alternative",
                vec![
                    MimePart::new("text/plain", text),
                    MimePart::new(
                        "multipart/related",
                        vec![
                            MimePart::new("text/html", NEWSLETTER_HTML),
                            MimePart::new(
                                "image/png",
                                include_bytes!("../demo/tidewater-banner.png").as_slice(),
                            )
                            .inline()
                            .cid(NEWSLETTER_BANNER),
                        ],
                    ),
                ],
            ),
            MimePart::new("application/gpx+xml", NEWSLETTER_ROUTES).attachment("winter-routes.gpx"),
        ],
    )
}

/// The Content-ID of the newsletter's banner.
const NEWSLETTER_BANNER: &str = "banner@tidewater-bikes.example";

const NEWSLETTER_ROUTES: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<gpx version="1.1" creator="Tidewater Bikes" xmlns="http://www.topografix.com/GPX/1/1">
  <trk><name>Lighthouse loop</name><trkseg>
    <trkpt lat="59.9127" lon="10.7461"/><trkpt lat="59.9035" lon="10.7212"/>
    <trkpt lat="59.8952" lon="10.7398"/><trkpt lat="59.9127" lon="10.7461"/>
  </trkseg></trk>
</gpx>
"#;

/// Bytes that only need a plausible size for the attachment chips.
fn demo_pdf() -> Vec<u8> {
    let mut bytes = b"%PDF-1.4\n% Hermod demo attachment\n".to_vec();
    bytes.resize(248_000, b' ');
    bytes
}

fn demo_png() -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.resize(1_320_000, 0);
    bytes
}

const NEWSLETTER_HTML: &str = r#"<!doctype html><html><body style="margin:0;background:#f4f1ea;font-family:Georgia,serif;color:#222">
<table width="100%" cellpadding="0" cellspacing="0"><tr><td align="center" style="padding:24px">
<table width="560" cellpadding="0" cellspacing="0" style="background:#ffffff;border-radius:8px">
<tr><td><img src="cid:banner@tidewater-bikes.example" width="560" height="140" alt="Coastal hills at sunrise"></td></tr>
<tr><td style="padding:28px 32px 8px;border-bottom:3px solid #2f6f5e">
<p style="margin:0;font:600 12px/1.4 Helvetica,Arial,sans-serif;letter-spacing:.12em;color:#2f6f5e">THE TIDEWATER DISPATCH · ISSUE 48</p>
<h1 style="margin:8px 0 12px;font-size:28px;line-height:1.2">Winter routes worth the cold</h1></td></tr>
<tr><td style="padding:20px 32px;font-size:16px;line-height:1.6">
<p>Hello Robin,</p>
<p>The first frost is here, and so is our favourite season for quiet roads. This issue collects three coastal loops our mechanics ride every December, a checklist for studded tyres, and a recipe for the cardamom buns we hand out at the Saturday group ride.</p>
<h2 style="font-size:20px;margin:24px 0 8px">1. The lighthouse loop · 42 km</h2>
<p>Flat, sheltered from the westerly wind and finishing at the harbour café. Ideal for a first winter ride.</p>
<p><img src="https://maps.tidewater-bikes.invalid/issue-48/lighthouse-loop.png" width="496" height="220" alt="Map of the lighthouse loop"></p>
<h2 style="font-size:20px;margin:24px 0 8px">2. Pine ridge climb · 61 km</h2>
<p>Two long climbs with views over the bay. Bring a second layer for the descent.</p>
<p style="margin:28px 0"><a href="https://tidewater-bikes.example/routes" style="background:#2f6f5e;color:#fff;padding:12px 20px;border-radius:6px;text-decoration:none;font-family:Helvetica,Arial,sans-serif">See all routes</a></p>
<p>The routes are attached as a GPX file for your bike computer. Questions? Write to <a href="mailto:dispatch@tidewater-bikes.example">dispatch@tidewater-bikes.example</a>.</p>
<p style="font-size:13px;color:#666">You receive this because you joined the Tidewater Bikes club. Unsubscribe any time at <a href="https://click.mailtrack.example/u/48?r=robin">tidewater-bikes.example/unsubscribe</a>.</p>
</td></tr></table></td></tr></table></body></html>"#;

macro_rules! mail {
    ($mailbox:expr, ($name:expr, $address:expr), $subject:expr, $minutes:expr, $seen:expr, $flagged:expr, $kind:expr, $body:expr) => {
        DemoMail {
            mailbox: $mailbox,
            from: ($name, $address),
            subject: $subject,
            body: $body,
            minutes_ago: $minutes,
            seen: $seen,
            flagged: $flagged,
            kind: $kind,
        }
    };
}

/// Markdown Robin wrote in Hermod and sent to Mara.
const HANDOVER_NOTES: &str = "## Studio handover\n\nHi Mara,\n\nhere is the **short version** \
    before I leave. The *lighting test* is done.\n\n- Keys are with reception\n- The plotter \
    needs new paper\n- Backups run at `02:00`\n\n\
    | Room | Booked | Hours |\n|:--|:-:|--:|\n| Model workshop | Tuesday | 3.5 |\n\
    | Meeting room 2 | Thursday | 2 |\n\n> Moving it two metres east works for me.\n\n\
    Everything else is on [the studio wiki](https://wiki.larkspur.example/studio).\n\nRobin\n";

/// Robin's work address (the demo mail below spells it out: the `mail!` pattern wants a pair).
#[cfg(test)]
const ROBIN_AT_WORK: (&str, &str) = ("Robin Vale", "robin@larkspur.example");

/// Robin's Markdown: sent to Mara, a note to self (in Sent and, delivered, in the Inbox) and a
/// message in Junk that only claims to be from Robin.
fn markdown_mails() -> Vec<DemoMail> {
    use Kind::Markdown;
    let note = "**Renew** the parking permit before *Friday*:\n\n1. Form from reception\n\
                2. Pay at the [city portal](https://parking.city.example)\n";
    vec![
        mail!(
            "Sent",
            ("Mara Lindqvist", "mara@larkspur.example"),
            "Studio handover notes",
            2 * DAY + 3 * HOUR,
            true,
            false,
            Markdown,
            HANDOVER_NOTES
        ),
        mail!(
            "Sent",
            ("Robin Vale", "robin@larkspur.example"),
            "Note to self: parking permit",
            20 * DAY,
            true,
            false,
            Markdown,
            note
        ),
        mail!(
            "INBOX",
            ("Robin Vale", "robin@larkspur.example"),
            "Note to self: parking permit",
            20 * DAY,
            true,
            false,
            Markdown,
            note
        ),
        mail!(
            "Junk",
            ("Robin Vale", "robin@larkspur.example"),
            "Your mailbox is almost full",
            DAY + 5 * HOUR,
            true,
            false,
            Markdown,
            "**Action needed:** your mailbox is almost full. Keep your mail: sign in at \
             [larkspur.example/mail](https://larkspur-mail.example.invalid/login) today.\n"
        ),
    ]
}

#[expect(clippy::too_many_lines, reason = "a list of demo messages")]
fn work_mails() -> Vec<DemoMail> {
    use Kind::{Encrypted, Invitation, Locked, Plain, Signed, Tampered, WithAttachments};
    let mut mails = markdown_mails();
    mails.extend(vec![
        mail!(
            "INBOX",
            ("Amara Okafor", "amara.okafor@larkspur.example.invalid"),
            "Invitation: Atlas: client presentation",
            31,
            false,
            false,
            Invitation,
            "Hi Robin,\n\nthe client would like to see the revised north wing before the board meets. Could you present the floor plan and the daylight study? Ines joins if she can.\n\nAmara"
        ),
        mail!(
            "INBOX",
            ("Mara Lindqvist", "mara@larkspur.example"),
            "Atlas: revised floor plan for the north wing",
            14,
            false,
            true,
            WithAttachments,
            "Hi Robin,\n\nattached is revision 4 of the floor plan, with the stair core moved two metres east as we discussed on Monday. I also added a photo from this morning's site visit: the north facade gets far more light than the survey suggested.\n\nCould you check the fire escape widths against the new layout before Thursday? Tobias needs the numbers for the structural review.\n\nThanks,\nMara\n\n--\nMara Lindqvist · Lead Architect\nLarkspur Analytics · https://larkspur.example"
        ),
        mail!(
            "INBOX",
            ("Tobias Okafor", "tobias@larkspur.example"),
            "Re: Load calculations for level 3",
            52,
            false,
            false,
            Signed,
            "Robin,\n\nthe numbers for level 3 look fine with the lighter slab. I would still like a second pair of eyes on the cantilever over the entrance; the deflection is close to the limit.\n\nCan we take 20 minutes after stand-up tomorrow?\n\nTobias"
        ),
        mail!(
            "INBOX",
            ("Priya Raman", "priya.raman@ferrowpike.example"),
            "Contract draft for the Harbor pavilion",
            2 * HOUR + 5,
            false,
            false,
            Plain,
            "Dear Robin,\n\nas promised, here is a summary of the open points in the contract draft for the Harbor pavilion:\n\n1. Payment schedule: 30 / 40 / 30 instead of 50 / 50.\n2. The maintenance period starts at handover, not at completion.\n3. We need a named contact for design changes after tender.\n\nI am available on Wednesday afternoon for a call. Let me know what suits you.\n\nKind regards,\nPriya Raman\nFerrow & Pike Architects"
        ),
        mail!(
            "INBOX",
            ("Larkspur IT", "it-desk@larkspur.example"),
            "Scheduled maintenance this Saturday, 07:00–09:00",
            3 * HOUR + 40,
            true,
            false,
            Tampered,
            "Hello all,\n\nthe file servers and the VPN will be unavailable on Saturday between 07:00 and 09:00 for scheduled maintenance. Please save your work and disconnect before then.\n\nNo action is needed otherwise.\n\nLarkspur IT"
        ),
        mail!(
            "INBOX",
            ("Elena Sorrentino", "elena@quillonpress.example"),
            "Interview questions for the spring issue",
            5 * HOUR,
            false,
            true,
            Plain,
            "Hi Robin,\n\nthank you again for agreeing to the interview. Here are the questions we would like to cover; feel free to skip any of them:\n\n- What drew you to adaptive reuse projects?\n- How do you balance daylight and energy targets?\n- Which recent building surprised you most?\n\nWe would publish in March. Would a 45 minute call next week work?\n\nBest,\nElena Sorrentino\nQuillon Press"
        ),
        mail!(
            "INBOX",
            ("Kenji Mori", "kenji.mori@larkspur.example"),
            "Lunch on Friday?",
            6 * HOUR + 30,
            true,
            false,
            Plain,
            "The new noodle place on Harbour Street opened. Friday at 12:30? I will ask Sofia too.\n\nKenji"
        ),
        mail!(
            "INBOX",
            ("Sofia Halvorsen", "sofia@larkspur.example"),
            "Team offsite: venue shortlist",
            DAY + 2 * HOUR,
            true,
            false,
            Plain,
            "Hi everyone,\n\nI narrowed the offsite venues down to three:\n\n- The Old Mill, Ashford (40 people, own kitchen)\n- Saltmarsh Lodge (30 people, sea view, a bit remote)\n- Greenhouse Studios in town (no overnight stay)\n\nPlease vote in the team channel by Friday.\n\nSofia"
        ),
        mail!(
            "INBOX",
            ("Grace Adeyemi", "grace@northwind-energy.example"),
            "Encrypted: tender figures",
            DAY + 5 * HOUR,
            false,
            false,
            Encrypted,
            "Hi Robin,\n\nhere are our figures for the Harbor tender, as agreed only for you and Mara:\n\n| Lot | Offer | Margin |\n|---|---|---|\n| Facade | 412,000 | 9 % |\n| Roof | 188,500 | 11 % |\n\nPlease do not forward this mail; the tender closes on the 18th.\n\nGrace"
        ),
        mail!(
            "INBOX",
            ("Mara Lindqvist", "mara@larkspur.example"),
            "Board: salary bands for next year",
            2 * DAY + 3 * HOUR,
            true,
            false,
            Locked,
            "Dear board,\n\nthe proposed salary bands for next year are attached to the minutes; in short, every band moves up by 3 %, the two junior bands by 5 %.\n\nPlease keep this within the board until the all-hands.\n\nMara"
        ),
        mail!(
            "INBOX",
            ("Mara Lindqvist", "mara@larkspur.example"),
            "Atlas: site meeting moved to Friday",
            31,
            false,
            false,
            Signed,
            "Hi Robin,\n\nthe site meeting for Atlas moves to Friday, 10:00, at the north entrance. Tobias joins for the structural walk-through; please bring the revised stair section.\n\nMara"
        ),
        mail!(
            "INBOX",
            ("Liam Brennan", "liam.brennan@larkspur.example"),
            "Daylight study results",
            DAY + 9 * HOUR,
            true,
            true,
            Plain,
            "Robin,\n\nthe daylight simulation finished overnight. Average daylight factor on level 2 is 3.1 %, which meets the target. Level 1 is at 1.8 % in the deep plan offices; light shelves would bring it to about 2.4 %.\n\nFull report is on the project drive under Atlas/Studies.\n\nLiam"
        ),
        mail!(
            "INBOX",
            ("Nadia Petrova", "nadia@larkspur.example"),
            "Holiday rota",
            2 * DAY + HOUR,
            true,
            false,
            Plain,
            "Hi Robin,\n\ncould you add your days off over the holidays to the rota by the end of the week? We need two people in the office on 28 and 29 December.\n\nThanks,\nNadia"
        ),
        mail!(
            "INBOX",
            ("Otto Brandt", "otto.brandt@brandt-timber.example"),
            "Quote for cross-laminated timber panels",
            2 * DAY + 6 * HOUR,
            true,
            false,
            Plain,
            "Dear Mr Vale,\n\nthank you for your enquiry. For 480 m² of CLT panels in 160 mm, including delivery to site, we can offer EUR 92,400 excluding VAT. Lead time is currently eleven weeks.\n\nThe offer is valid until the end of January.\n\nYours sincerely,\nOtto Brandt\nBrandt Timber"
        ),
        mail!(
            "INBOX",
            ("Rafael Ortega", "rafael@larkspur.example"),
            "Re: Render settings for the competition entry",
            3 * DAY,
            true,
            false,
            Plain,
            "I switched the renders to the warmer evening light, it reads much better. New versions are in the shared folder.\n\nRafael"
        ),
        mail!(
            "INBOX",
            ("Aiyana Clearwater", "aiyana@cityplanning.example"),
            "Planning committee date confirmed",
            3 * DAY + 4 * HOUR,
            true,
            true,
            Plain,
            "Dear Robin,\n\nthe planning committee will discuss the Atlas application on 14 January at 10:00 in the council chamber. You are welcome to present for up to ten minutes.\n\nPlease send any additional material by 7 January.\n\nRegards,\nAiyana Clearwater\nCity Planning Office"
        ),
        mail!(
            "INBOX",
            ("Mara Lindqvist", "mara@larkspur.example"),
            "Material samples arrived",
            4 * DAY,
            true,
            false,
            Plain,
            "The brick and timber samples arrived, they are on the table in meeting room 2. The darker brick looks great next to the oak.\n\nMara"
        ),
        mail!(
            "INBOX",
            ("Larkspur People", "people@larkspur.example"),
            "Your annual review is scheduled",
            5 * DAY,
            true,
            false,
            Plain,
            "Hello Robin,\n\nyour annual review with Nadia Petrova is scheduled for 18 December at 14:00. Please complete the self-assessment form beforehand.\n\nLarkspur People Team"
        ),
        mail!(
            "INBOX",
            ("Tobias Okafor", "tobias@larkspur.example"),
            "Site visit photos",
            6 * DAY,
            true,
            false,
            Plain,
            "Uploaded the photos from the Harbor site visit. The ground is wetter than expected near the quay wall; we should talk to the geotechnical engineer.\n\nTobias"
        ),
        mail!(
            "INBOX",
            ("Quillon Press", "events@quillonpress.example"),
            "Invitation: Architecture Book Night",
            8 * DAY,
            true,
            false,
            Plain,
            "You are invited to our Architecture Book Night on 12 December at the Quillon Press shop. Wine, conversation and the launch of 'Buildings That Breathe'.\n\nRSVP by replying to this message."
        ),
        mail!(
            "INBOX",
            ("Kenji Mori", "kenji.mori@larkspur.example"),
            "BIM model handover checklist",
            12 * DAY,
            true,
            false,
            Plain,
            "Here is the checklist for the BIM handover. Please tick off your parts by the end of the month.\n\nKenji"
        ),
        mail!(
            "Projects/Atlas",
            ("Mara Lindqvist", "mara@larkspur.example"),
            "Atlas kick-off notes",
            30 * DAY,
            true,
            false,
            Plain,
            "Notes from the kick-off are on the project drive. Key dates: concept in December, planning in January, tender in April."
        ),
        mail!(
            "Projects/Atlas",
            ("Liam Brennan", "liam.brennan@larkspur.example"),
            "Energy targets for Atlas",
            25 * DAY,
            true,
            false,
            Plain,
            "The client confirmed the energy targets: 45 kWh/m²a for heating, PV on the whole roof."
        ),
        mail!(
            "Projects/Atlas",
            ("Aiyana Clearwater", "aiyana@cityplanning.example"),
            "Pre-application feedback",
            20 * DAY,
            false,
            false,
            Plain,
            "The pre-application feedback is positive overall. The committee would like to see more greenery on the street side."
        ),
        mail!(
            "Projects/Harbor",
            ("Priya Raman", "priya.raman@ferrowpike.example"),
            "Harbor pavilion brief",
            40 * DAY,
            true,
            false,
            Plain,
            "Attached you find the brief for the pavilion. Looking forward to working together."
        ),
        mail!(
            "Receipts",
            ("Northline Rail", "tickets@northline.example"),
            "Your ticket: Westport → Ashford",
            15 * DAY,
            true,
            false,
            Plain,
            "Booking reference K7Q-22M. Departure 08:14, platform 3. Have a good trip."
        ),
        mail!(
            "Archive",
            ("Sofia Halvorsen", "sofia@larkspur.example"),
            "Summer party photos",
            150 * DAY,
            true,
            false,
            Plain,
            "The photos from the summer party are online. Thanks to everyone who helped!"
        ),
        mail!(
            "Sent",
            ("Mara Lindqvist", "mara@larkspur.example"),
            "Re: Stair core position",
            3 * DAY + 2 * HOUR,
            true,
            false,
            Plain,
            "Moving it two metres east works for me. It frees up the corner for the meeting room."
        ),
        mail!(
            "Sent",
            ("Priya Raman", "priya.raman@ferrowpike.example"),
            "Harbor pavilion: next steps",
            9 * DAY,
            true,
            false,
            Plain,
            "Dear Priya,\n\nthank you for the meeting. I will send the contract comments by next week.\n\nBest regards\n\n-- \nRobin"
        ),
        // Left in Drafts by another client: found by a search, it opens for writing.
        mail!(
            "Drafts",
            ("Mara Lindqvist", "mara@larkspur.example"),
            "Glazing samples: open questions",
            5 * HOUR,
            true,
            false,
            Plain,
            "Mara,\n\nbefore we order the glazing samples: do we need the triple glazing on the courtyard side too?"
        ),
        mail!(
            "Trash",
            ("Deals Daily", "offers@dealsdaily.example"),
            "Last chance: 70 % off office chairs",
            2 * DAY,
            true,
            false,
            Plain,
            "Our biggest sale of the year ends tonight."
        ),
        mail!(
            "Junk",
            ("Prize Centre", "winner@prize-centre.example"),
            "You have won a cruise!!!",
            DAY,
            false,
            false,
            Plain,
            "Claim your prize now by sending your bank details."
        ),
    ]);
    mails
}

#[expect(clippy::too_many_lines, reason = "a list of demo messages")]
fn personal_mails() -> Vec<DemoMail> {
    use Kind::{Newsletter, Plain};
    vec![
        mail!(
            "INBOX",
            ("Tidewater Bikes", "dispatch@tidewater-bikes.example"),
            "The Tidewater Dispatch: Winter routes worth the cold",
            35,
            false,
            false,
            Newsletter,
            "THE TIDEWATER DISPATCH · ISSUE 48\n\nWinter routes worth the cold\n\nHello Robin,\n\nthe first frost is here, and so is our favourite season for quiet roads. This issue collects three coastal loops, a checklist for studded tyres and a recipe for cardamom buns.\n\nSee all routes: https://tidewater-bikes.example/routes"
        ),
        mail!(
            "INBOX",
            ("Ingrid Vale", "ingrid.vale@fjordmail.example"),
            "Sunday dinner",
            3 * HOUR,
            false,
            false,
            Plain,
            "Hi love,\n\nare you coming on Sunday? Dad is making his fish soup. Bring the photos from Lisbon if you can!\n\nMum"
        ),
        mail!(
            "INBOX",
            ("Jonas Weber", "jonas.weber@fjordmail.example"),
            "Climbing on Thursday?",
            7 * HOUR,
            true,
            true,
            Plain,
            "The new bouldering wall opened at the Rockhouse. Thursday after work? I can pick you up at 18:30.\n\nJonas"
        ),
        mail!(
            "INBOX",
            ("Harbourview Dental", "reception@harbourview-dental.example"),
            "Appointment reminder: 16 December, 09:15",
            DAY + 3 * HOUR,
            true,
            false,
            Plain,
            "This is a reminder of your appointment on 16 December at 09:15 with Dr. Amara Nwosu. Reply to this message to reschedule."
        ),
        mail!(
            "INBOX",
            ("Fjordmail", "noreply@fjordmail.example"),
            "Your storage is 80 % full",
            2 * DAY + 3 * HOUR,
            true,
            false,
            Plain,
            "Your mailbox uses 12 of 15 GB. Delete old messages or upgrade your plan."
        ),
        mail!(
            "INBOX",
            ("Westport Library", "loans@westport-library.example"),
            "Two loans are due on Friday",
            3 * DAY + HOUR,
            false,
            false,
            Plain,
            "'The Timber Age' and 'Light and Space' are due on Friday. You can renew them online."
        ),
        mail!(
            "INBOX",
            ("Anna Kowalski", "anna.k@fjordmail.example"),
            "Photos from the wedding",
            4 * DAY + 5 * HOUR,
            true,
            false,
            Plain,
            "Finally sorted the wedding photos! The album link is below. My favourite is the one on the pier.\n\nhttps://photos.fjordmail.example/album/winter-wedding\n\nAnna"
        ),
        mail!(
            "INBOX",
            ("Greenleaf Co-op", "orders@greenleaf.example"),
            "Your vegetable box is on its way",
            5 * DAY + 2 * HOUR,
            true,
            false,
            Plain,
            "This week: kale, beetroot, winter squash, apples and a jar of plum jam."
        ),
        mail!(
            "INBOX",
            ("Jonas Weber", "jonas.weber@fjordmail.example"),
            "Ski trip in February",
            9 * DAY,
            true,
            false,
            Plain,
            "We found a cabin for the second week of February, sleeps six. Are you in?"
        ),
        mail!(
            "Sent",
            ("Jonas Weber", "jonas.weber@fjordmail.example"),
            "Re: Ski trip in February",
            8 * DAY,
            true,
            false,
            Plain,
            "Count me in! I can drive if we leave on Friday morning."
        ),
        mail!(
            "Archive",
            ("Ingrid Vale", "ingrid.vale@fjordmail.example"),
            "Recipe for the fish soup",
            60 * DAY,
            true,
            true,
            Plain,
            "As promised: the fish soup recipe from grandma's notebook."
        ),
    ]
}

fn club_mails() -> Vec<DemoMail> {
    use Kind::{Newsletter, Plain};
    vec![
        mail!(
            "INBOX",
            ("Fjordside Rowing Club", "captain@fjordside-rowing.example"),
            "Saturday crew list and the new boat",
            50,
            false,
            false,
            Plain,
            "Hello rowers,\n\nSaturday's outing starts at 08:00 sharp from the north jetty. The new coxed four arrived on Wednesday; Robin, you are in seat three.\n\nBring a warm layer, the forecast says 4 degrees and a light easterly.\n\nSee you on the water,\nAstrid"
        ),
        mail!(
            "INBOX",
            ("Heathermail", "news@heathermail.example"),
            "Your mailbox in December: more space, same address",
            5 * HOUR,
            false,
            false,
            Newsletter,
            "HEATHERMAIL · DECEMBER NEWS\n\nYour mailbox now holds 10 GB.\n\nNothing to do on your side: POP3 and SMTP settings stay the same."
        ),
        mail!(
            "INBOX",
            ("Oskar Lund", "oskar.lund@heathermail.example"),
            "Photos from the regatta",
            DAY + 2 * HOUR,
            false,
            false,
            Plain,
            "Hi Robin,\n\nthe photos from last weekend are up in the club album. The one of the finish line is my favourite; we were 0.4 seconds ahead!\n\nOskar"
        ),
        mail!(
            "INBOX",
            (
                "Fjordside Rowing Club",
                "treasurer@fjordside-rowing.example"
            ),
            "Membership fee 2027",
            3 * DAY,
            false,
            false,
            Plain,
            "Dear members,\n\nthe annual fee for 2027 stays at 180 EUR. Please transfer it by 31 January; the details are on the club website.\n\nThank you,\nMalin, treasurer"
        ),
    ]
}

/// The mbox file "Import mail…" reads in the demo: two messages to import (one read and
/// flagged) and one a mail program had marked deleted. Importing it again finds duplicates.
pub(crate) const IMPORT_MBOX: &str = "From ines@example.invalid Sat Mar  7 09:12:00 2026
Status: RO
X-Status: F
From: Ines Duarte <ines@example.invalid>
To: you@example.invalid
Subject: Postcard from Lisbon
Date: Sat, 7 Mar 2026 09:12:00 +0000
Message-ID: <postcard.lisbon@example.invalid>

The trams are as yellow as promised.
>From the castle you can see the whole river.

From billing@example.invalid Mon Feb  2 08:00:00 2026
Status: O
From: Billing <billing@example.invalid>
To: you@example.invalid
Subject: Your invoice for January
Date: Mon, 2 Feb 2026 08:00:00 +0000
Message-ID: <invoice.january@example.invalid>

The invoice is attached in the real world.

From spam@example.invalid Sun Feb  1 08:00:00 2026
X-Status: D
From: Prize Office <spam@example.invalid>
Subject: You won!
Message-ID: <won@example.invalid>

Deleted long ago.
";

/// The directory "Import .eml folder tree…" reads in the demo (see [`write_import_tree`]).
pub(crate) const IMPORT_TREE_NAME: &str = "Club archive";

/// Writes the demo's `.eml` tree afresh into `root`: four mails in three nested folders (the
/// top one holds mail and a folder), one of them twice, and a file that is not mail. Importing
/// it again finds duplicates only.
pub(crate) fn write_import_tree(root: &std::path::Path) -> std::io::Result<()> {
    let tree_mail = |subject: &str, id: &str| {
        format!(
            "From: Club Secretary <secretary@heathermail.example>\r\n\
             To: robin.vale@heathermail.example\r\nSubject: {subject}\r\n\
             Date: Sat, 4 Apr 2015 10:00:00 +0000\r\nMessage-ID: <{id}@heathermail.example>\r\n\
             \r\nFrom the club's old archive.\r\n"
        )
    };
    if root.exists() {
        std::fs::remove_dir_all(root)?;
    }
    let regatta = root.join("Regattas").join("2015");
    std::fs::create_dir_all(&regatta)?;
    let files = [
        (
            root.join("0001.eml"),
            tree_mail("Membership renewal 2015", "renewal"),
        ),
        (
            root.join("0002.eml"),
            tree_mail("Spring cleaning at the boathouse", "cleaning"),
        ),
        (
            root.join("Regattas").join("0003.eml"),
            tree_mail("Regatta calendar", "calendar"),
        ),
        (
            regatta.join("0004.eml"),
            tree_mail("Results of the autumn regatta", "results"),
        ),
        (
            regatta.join("0005.eml"),
            tree_mail("Results of the autumn regatta", "results"),
        ),
        (root.join("0006.eml"), "not a mail at all".to_owned()),
    ];
    for (path, contents) in files {
        std::fs::write(path, contents)?;
    }
    Ok(())
}

/// The settings file "Import settings…" reads in the demo: one new account.
pub(crate) const IMPORT_SETTINGS: &str = r#"# Hermod settings, exported without passwords.

[[account]]
id = "travel"

[account.imap]
host = "imap.travel.example.invalid"
port = 993
security = "tls"
username = "you@travel.example.invalid"

[account.sender]
name = "You on the road"
email = "you@travel.example.invalid"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_demo_invitation_is_an_imip_request_to_robin() {
        let mails = work_mails();
        let Some(invitation) = mails.iter().find(|mail| mail.kind == Kind::Invitation) else {
            panic!("the work mail has an invitation");
        };
        let raw = build(
            invitation,
            ("Robin Vale", "robin@larkspur.example"),
            0,
            None,
        );
        let parts = hermod_mime::calendar_parts(&raw);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].method.as_deref(), Some("REQUEST"));
        assert!(parts[0].text.contains("mailto:robin@larkspur.example\r\n"));
        assert!(parts[0].text.contains("DTSTART:19700102T150000\r\n"));
    }

    /// The demo's Markdown is written as compose writes it: marked, its text unchanged.
    #[test]
    fn the_demo_markdown_is_marked_as_compose_writes_it() {
        let mails = work_mails();
        let Some(notes) = mails
            .iter()
            .find(|mail| mail.subject == "Studio handover notes")
        else {
            panic!("the work mail has the handover notes");
        };
        let raw = build(notes, ROBIN_AT_WORK, 0, None);
        assert_eq!(
            hermod_mime::markdown_source(&raw)
                .as_deref()
                .map(str::trim_end),
            Some(HANDOVER_NOTES.trim_end())
        );
        let (html, _) = hermod_mime::render_markdown(HANDOVER_NOTES);
        assert!(html.contains("<h2>Studio handover</h2>"), "{html}");
    }

    #[test]
    fn the_demo_newsletter_has_an_inline_banner_links_and_a_file() {
        let mails = personal_mails();
        let Some(newsletter) = mails.iter().find(|mail| mail.kind == Kind::Newsletter) else {
            panic!("the personal mail has a newsletter");
        };
        let raw = build(
            newsletter,
            ("Robin Vale", "robin@fjordmail.example"),
            0,
            None,
        );
        let shown = hermod_mime::display(&raw);
        let html = shown.sanitized_html.unwrap_or_default();
        assert!(
            html.contains("<img src=\"data:image/png;base64,iVBORw0KGgo"),
            "{html:.400}"
        );
        assert!(html.contains("href=\"https://click.mailtrack.example/u/48?r=robin\""));
        assert_eq!(
            hermod_mime::display_with_remote_images(&raw).remote_images,
            ["https://maps.tidewater-bikes.invalid/issue-48/lighthouse-loop.png"],
            "a remote image to block"
        );
        let files: Vec<_> = shown
            .attachments
            .iter()
            .filter_map(|file| file.filename.as_deref())
            .collect();
        assert_eq!(files, ["winter-routes.gpx"]);
    }
}
