//! The user's own Markdown in the reader: formatted when the user wrote it in Hermod (in Sent,
//! in Drafts, or a mail to oneself whose copy is in Sent), text for everything else, also when
//! someone else claims the user's address, and rendered as safely as HTML mail.

use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineSettings, ImapServer, Incoming,
    MessageId, PassphrasePrompt, SendOptions, Sender, SmtpServer,
};
use hermod_imap::SpecialUse;
use hermod_mime::{Draft, Mailbox};
use hermod_protocol::DisplayMessage;
use tempfile::TempDir;

const ME: &str = "me@example.org";

const NOTE: &str = "## Plan\n\n**hermod** is *ready*:\n\n- one\n- two\n\n> quoted\n\n\
                    `code` and [a link](https://example.org/page)\n";

fn account_id() -> AccountId {
    AccountId::new("work").expect("valid account id")
}

fn account() -> AccountConfig {
    AccountConfig {
        id: account_id(),
        incoming: Incoming::Imap(ImapServer {
            host: "imap.example.org".to_owned(),
            port: 993,
            security: ConnectionSecurity::Tls,
            username: ME.to_owned(),
        }),
        smtp: Some(SmtpServer {
            host: "smtp.example.org".to_owned(),
            port: 587,
            security: ConnectionSecurity::StartTls,
            username: ME.to_owned(),
        }),
        sender: Some(Sender {
            name: Some("Me".to_owned()),
            email: ME.to_owned(),
        }),
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
    }
}

/// A message as Hermod's compose writes it (its text marked as Markdown).
fn written(from: &str, to: &str, subject: &str, message_id: &str, markdown: &str) -> Vec<u8> {
    let mailbox = |email: &str| Mailbox {
        name: None,
        email: email.to_owned(),
    };
    let draft = Draft {
        from: Some(mailbox(from)),
        to: vec![mailbox(to)],
        subject: subject.to_owned(),
        body_markdown: markdown.to_owned(),
        ..Draft::default()
    };
    hermod_mime::compose_draft(&draft, message_id).expect("composed")
}

struct Setup {
    _directory: TempDir,
    server: FakeServer,
    engine: Engine<FakeConnector>,
}

impl Setup {
    fn new() -> Self {
        let server = FakeServer::new(CONDSTORE_MOVE_UIDPLUS);
        server.add_special_mailbox("Sent", SpecialUse::Sent);
        server.add_special_mailbox("Drafts", SpecialUse::Drafts);
        server.add_special_mailbox("Junk", SpecialUse::Junk);
        let directory = TempDir::new().expect("temp dir");
        let engine = Engine::open(
            directory.path(),
            vec![account()],
            FakeConnector(server.clone()),
            EngineSettings::default(),
        )
        .expect("open engine");
        Self {
            _directory: directory,
            server,
            engine,
        }
    }

    /// Delivers `raw` to `mailbox`, syncs and opens it.
    async fn open(&self, mailbox: &str, raw: &[u8]) -> DisplayMessage {
        self.open_received(mailbox, raw, None).await
    }

    /// [`Self::open`] for a message received at `received` (Unix seconds; None: now).
    async fn open_received(
        &self,
        mailbox: &str,
        raw: &[u8],
        received: Option<i64>,
    ) -> DisplayMessage {
        self.server.deliver_received(mailbox, raw, received);
        self.engine.sync(&account_id()).await.expect("sync");
        let newest = self
            .engine
            .messages_named(&account_id(), mailbox, 0, 100)
            .await
            .expect("list")
            .into_iter()
            .map(|message| message.id)
            .max()
            .expect("delivered");
        self.engine
            .open_message(MessageId(newest), PassphrasePrompt::Never)
            .await
            .expect("open")
    }
}

fn assert_formatted(shown: &DisplayMessage) {
    assert!(shown.own_markdown, "formatted");
    let html = shown.sanitized_html.as_deref().expect("rendered");
    for element in [
        "<h2>Plan</h2>",
        "<strong>hermod</strong>",
        "<em>ready</em>",
        "<li>one</li>",
        "<blockquote>",
        "<code>code</code>",
        "href=\"https://example.org/page\"",
    ] {
        assert!(html.contains(element), "{element} in {html}");
    }
    // The text view keeps the source.
    assert!(
        shown.body_text.contains("**hermod**"),
        "{}",
        shown.body_text
    );
}

fn assert_text_only(shown: &DisplayMessage) {
    assert!(!shown.own_markdown, "not formatted");
    assert_eq!(shown.sanitized_html, None);
    assert!(
        shown.body_text.contains("**hermod**"),
        "{}",
        shown.body_text
    );
}

#[tokio::test]
async fn own_markdown_in_sent_and_drafts_is_formatted() {
    let setup = Setup::new();
    let sent = written(ME, "ada@example.net", "Plan", "plan-1@example.org", NOTE);
    assert_formatted(&setup.open("Sent", &sent).await);
    let draft = written(ME, "ada@example.net", "Draft", "draft-1@example.org", NOTE);
    assert_formatted(&setup.open("Drafts", &draft).await);
}

#[tokio::test]
async fn a_mail_to_oneself_is_formatted_in_the_inbox() {
    let setup = Setup::new();
    let draft = Draft {
        from: Some(Mailbox {
            name: None,
            email: ME.to_owned(),
        }),
        to: vec![Mailbox {
            name: None,
            email: ME.to_owned(),
        }],
        subject: "Note to self".to_owned(),
        body_markdown: NOTE.to_owned(),
        ..Draft::default()
    };
    setup
        .engine
        .send(&account_id(), draft, SendOptions::default())
        .await
        .expect("sent");
    setup.engine.sync(&account_id()).await.expect("sync");
    let delivered = setup.server.sent_mail().last().expect("sent").raw.clone();
    assert_formatted(&setup.open("INBOX", delivered.as_bytes()).await);
}

/// The copy in Sent counts when it arrived about when the message did: the lookup searches
/// that time only, not all of Sent.
#[tokio::test]
async fn a_copy_in_sent_counts_only_from_about_the_same_time() {
    const DAY: i64 = 24 * 60 * 60;
    let setup = Setup::new();
    let now = 1_800_000_000;
    let recent = written(ME, ME, "Recent", "recent-1@example.org", NOTE);
    setup
        .server
        .deliver_received("Sent", &recent, Some(now - 2 * DAY));
    assert_formatted(&setup.open_received("INBOX", &recent, Some(now)).await);
    let old = written(ME, ME, "Old", "old-1@example.org", NOTE);
    setup
        .server
        .deliver_received("Sent", &old, Some(now - 90 * DAY));
    assert_text_only(&setup.open_received("INBOX", &old, Some(now)).await);
}

/// Someone else's address, or the user's address in mail the user did not write here: text.
#[tokio::test]
async fn foreign_and_forged_markdown_stays_text() {
    let setup = Setup::new();
    // Marked as Markdown by another sender.
    let foreign = written("ada@example.net", ME, "Hi", "hi-1@example.net", NOTE);
    assert_text_only(&setup.open("INBOX", &foreign).await);
    // The user's address forged, in the Inbox and in Junk.
    let forged = written(ME, ME, "Forged", "forged-1@example.net", NOTE);
    assert_text_only(&setup.open("INBOX", &forged).await);
    assert_text_only(&setup.open("Junk", &forged).await);
    // The user's address with the Message-ID of a message in Sent, but other text.
    let sent = written(
        ME,
        "ada@example.net",
        "Plan",
        "plan-2@example.org",
        "**hermod** sent\n",
    );
    assert!(setup.open("Sent", &sent).await.own_markdown);
    let copied = written(ME, ME, "Plan", "plan-2@example.org", NOTE);
    assert_text_only(&setup.open("INBOX", &copied).await);
    // In Sent, but from an address that is not the user's.
    let other = written("ada@example.net", ME, "Odd", "odd-1@example.net", NOTE);
    assert_text_only(&setup.open("Sent", &other).await);
}

/// Mail from another client is plain text, even the user's own in Sent.
#[tokio::test]
async fn unmarked_text_stays_text() {
    let setup = Setup::new();
    let raw = format!(
        "From: {ME}\r\nTo: ada@example.net\r\nSubject: Plain\r\nMessage-ID: <plain-1@example.org>\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\r\n**hermod**\r\n"
    );
    assert_text_only(&setup.open("Sent", raw.as_bytes()).await);
}

/// Raw HTML in the user's own Markdown stays text, and remote images stay blocked.
#[tokio::test]
async fn raw_html_stays_escaped_and_remote_images_blocked() {
    let setup = Setup::new();
    let markdown = "Hi <script>alert(1)</script> <b>bold</b>\n\n\
                    <iframe src=\"https://evil.example/\"></iframe>\n\n\
                    ![pixel](https://tracker.example/p.png)\n";
    let raw = written(
        ME,
        "ada@example.net",
        "Html",
        "html-1@example.org",
        markdown,
    );
    let shown = setup.open("Sent", &raw).await;
    assert!(shown.own_markdown);
    let html = shown.sanitized_html.expect("rendered");
    for live in [
        "<script",
        "<b>",
        "<iframe",
        "tracker.example",
        "hermod-remote",
    ] {
        assert!(!html.contains(live), "{live} in {html}");
    }
    assert!(
        html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "{html}"
    );
    assert!(html.contains("&lt;b&gt;bold&lt;/b&gt;"), "{html}");
    assert_eq!(shown.remote_images.count, 1);
    assert_eq!(
        shown.remote_images.state,
        hermod_protocol::RemoteImageState::Blocked
    );
}
