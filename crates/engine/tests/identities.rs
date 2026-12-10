//! Sender identities against the fake server: a reply comes from the address the mail was
//! sent to, with that identity's signature where the settings put it, and is sent from it.

use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineSettings, IdentityConfig,
    ImapServer, Incoming, MessageId, SendOptions, Sender, SmtpServer,
};
use hermod_imap::SpecialUse;
use hermod_mime::ReplyKind;
use hermod_protocol::{GeneralSettings, SignaturePosition};
use tempfile::TempDir;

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
            username: "me@example.org".to_owned(),
        }),
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        smtp: Some(SmtpServer {
            host: "smtp.example.org".to_owned(),
            port: 587,
            security: ConnectionSecurity::StartTls,
            username: "me@example.org".to_owned(),
        }),
        sender: Some(Sender {
            name: Some("Me".to_owned()),
            email: "me@example.org".to_owned(),
        }),
    }
}

fn identity(email: &str, name: &str, signature: &str, default: bool) -> IdentityConfig {
    IdentityConfig {
        account: account_id(),
        name: Some(name.to_owned()),
        email: email.to_owned(),
        signature: Some(signature.to_owned()),
        default,
    }
}

struct Setup {
    _directory: TempDir,
    server: FakeServer,
    engine: Engine<FakeConnector>,
}

impl Setup {
    async fn new() -> Self {
        let directory = TempDir::new().expect("temp dir");
        let server = FakeServer::new(CONDSTORE_MOVE_UIDPLUS);
        server.add_special_mailbox("Sent", SpecialUse::Sent);
        server.deliver(
            "INBOX",
            b"From: Bob <bob@example.org>\r\nTo: Sales <SALES@example.org>\r\n\
              Subject: Offer\r\nMessage-ID: <offer@example.org>\r\n\r\nYour price?\r\n",
        );
        let engine = Engine::open(
            directory.path(),
            vec![account()],
            FakeConnector(server.clone()),
            EngineSettings::default(),
        )
        .expect("open engine")
        .with_identities(vec![
            identity("me@example.org", "Me", "Me, personally", true),
            identity("sales@example.org", "Sales team", "The sales team", false),
        ]);
        engine.sync(&account_id()).await.expect("first sync");
        Self {
            _directory: directory,
            server,
            engine,
        }
    }

    async fn offer(&self) -> MessageId {
        let listed = self
            .engine
            .messages_named(&account_id(), "INBOX", 0, 10)
            .await
            .expect("messages");
        MessageId(listed.first().expect("the offer").id)
    }
}

#[tokio::test]
async fn a_reply_comes_from_the_address_the_mail_was_sent_to() {
    let setup = Setup::new().await;
    let offer = setup.offer().await;
    let reply = setup
        .engine
        .reply_draft(offer, ReplyKind::Reply)
        .await
        .expect("reply");
    let from = reply.from.clone().expect("from");
    assert_eq!(from.email, "sales@example.org");
    // Below the quote by default.
    assert!(
        reply.body_markdown.ends_with("\n-- \nThe sales team\n"),
        "{}",
        reply.body_markdown
    );

    setup
        .engine
        .send(&account_id(), reply, SendOptions::default())
        .await
        .expect("send");
    setup.engine.sync(&account_id()).await.expect("sync");
    let sent = setup.server.sent_mail();
    let raw = &sent.last().expect("sent").raw;
    assert!(
        raw.contains("From: \"Sales team\" <sales@example.org>")
            || raw.contains("From: Sales team <sales@example.org>"),
        "{raw}"
    );
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn the_signature_goes_above_the_quote_when_set() {
    let setup = Setup::new().await;
    let general = GeneralSettings {
        signature_position: SignaturePosition::AboveQuote,
        ..setup.engine.general_settings().await.expect("settings")
    };
    setup
        .engine
        .set_general_settings(general)
        .await
        .expect("saved");
    let reply = setup
        .engine
        .reply_draft(setup.offer().await, ReplyKind::Reply)
        .await
        .expect("reply");
    let signature = reply
        .body_markdown
        .find("-- \nThe sales team")
        .expect("signed");
    let quote = reply.body_markdown.find("> Your price?").expect("quoted");
    assert!(signature < quote, "{}", reply.body_markdown);

    // Mail to an address that is no identity comes from the default.
    let mut draft = reply;
    draft.from = None;
    setup
        .engine
        .send(&account_id(), draft, SendOptions::default())
        .await
        .expect("send");
    setup.engine.sync(&account_id()).await.expect("sync");
    let sent = setup.server.sent_mail();
    assert!(sent.last().expect("sent").raw.contains("<me@example.org>"));
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn a_removed_account_takes_its_identities_along() {
    keyring_core::set_default_store(keyring_core::mock::Store::new().expect("mock keyring"));
    let setup = Setup::new().await;
    setup
        .engine
        .remove_account(&account_id())
        .await
        .expect("removed");
    assert_eq!(setup.engine.config().identities, []);

    // An account added again under the same id sends from its own sender only.
    setup.engine.add_account(account()).await.expect("added");
    let identities = setup.engine.identities(&account_id()).expect("identities");
    let emails: Vec<&str> = identities
        .iter()
        .map(|identity| identity.email.as_str())
        .collect();
    assert_eq!(emails, ["me@example.org"]);
    assert_eq!(identities[0].signature, None);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn identities_of_unknown_accounts_are_kept_in_the_file_but_not_used() {
    let directory = TempDir::new().expect("temp dir");
    let engine = Engine::open(
        directory.path(),
        vec![account()],
        FakeConnector(FakeServer::new(CONDSTORE_MOVE_UIDPLUS)),
        EngineSettings::default(),
    )
    .expect("open engine")
    .with_identities(vec![IdentityConfig {
        account: AccountId::new("gone").expect("id"),
        ..identity("old@example.org", "Old", "Old", true)
    }]);
    assert_eq!(engine.config().identities.len(), 1);
    assert_eq!(
        engine.identities(&account_id()).expect("identities")[0].email,
        "me@example.org"
    );
    engine.shutdown().await;
}

#[tokio::test]
async fn a_hand_edited_identity_with_a_control_character_is_kept_but_not_used() {
    let directory = TempDir::new().expect("temp dir");
    let engine = Engine::open(
        directory.path(),
        vec![account()],
        FakeConnector(FakeServer::new(CONDSTORE_MOVE_UIDPLUS)),
        EngineSettings::default(),
    )
    .expect("open engine")
    .with_identities(vec![identity(
        "sales@example.org",
        "Sales\tTeam",
        "S",
        true,
    )]);
    assert_eq!(engine.config().identities.len(), 1);
    let usable = engine.identities(&account_id()).expect("identities");
    assert_eq!(usable.len(), 1);
    assert_eq!(usable[0].email, "me@example.org");
    engine.shutdown().await;
}

#[tokio::test]
async fn saving_the_identities_keeps_a_hand_edited_one_that_is_not_used() {
    let directory = TempDir::new().expect("temp dir");
    let engine = Engine::open(
        directory.path(),
        vec![account()],
        FakeConnector(FakeServer::new(CONDSTORE_MOVE_UIDPLUS)),
        EngineSettings::default(),
    )
    .expect("open engine")
    .with_identities(vec![identity(
        "sales@example.org",
        "Sales\tTeam",
        "S",
        false,
    )]);
    let mut usable = engine.identities(&account_id()).expect("identities");
    usable[0].signature = Some("Me".to_owned());
    engine
        .set_identities(&account_id(), usable)
        .await
        .expect("saved");
    let emails: Vec<String> = engine
        .config()
        .identities
        .into_iter()
        .map(|identity| identity.email)
        .collect();
    assert_eq!(emails, ["sales@example.org", "me@example.org"]);
    engine.shutdown().await;
}

#[tokio::test]
async fn a_saved_draft_keeps_the_identity_it_is_from() {
    let setup = Setup::new().await;
    let draft = hermod_mime::Draft {
        from: Some(hermod_mime::Mailbox {
            name: None,
            email: "Sales@example.org".to_owned(),
        }),
        subject: "Quote".to_owned(),
        body_markdown: "Hello".to_owned(),
        ..hermod_mime::Draft::default()
    };
    let id = setup
        .engine
        .save_draft(&account_id(), None, draft, SendOptions::default())
        .await
        .expect("saved");
    let saved = setup.engine.draft(id).await.expect("draft");
    let from = saved.draft.from.expect("from");
    assert_eq!(from.email, "sales@example.org");
    assert_eq!(from.name.as_deref(), Some("Sales team"));
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn saving_and_resuming_a_draft_does_not_add_the_signature_again() {
    let setup = Setup::new().await;
    let body = "Hello\n\n-- \nSales team\n";
    let draft = hermod_mime::Draft {
        from: Some(hermod_mime::Mailbox {
            name: None,
            email: "sales@example.org".to_owned(),
        }),
        subject: "Quote".to_owned(),
        body_markdown: body.to_owned(),
        ..hermod_mime::Draft::default()
    };
    let id = setup
        .engine
        .save_draft(&account_id(), None, draft, SendOptions::default())
        .await
        .expect("saved");
    let first = setup.engine.draft(id).await.expect("draft");
    let id = setup
        .engine
        .save_draft(&account_id(), Some(id), first.draft, SendOptions::default())
        .await
        .expect("saved again");
    let second = setup.engine.draft(id).await.expect("draft");
    assert_eq!(second.draft.body_markdown.matches("Sales team").count(), 1);
    assert_eq!(second.draft.from.expect("from").email, "sales@example.org");
    setup.engine.shutdown().await;
}
