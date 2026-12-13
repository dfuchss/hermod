//! Sender identities against the fake server: a reply comes from the address the mail was
//! sent to, with that identity's reply signature where the settings put it, and is sent from
//! it. Named signatures are saved, chosen per identity and moved out of old inline ones.

use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineSettings, IdentityConfig,
    ImapServer, Incoming, MessageId, SendOptions, Sender, SmtpServer,
};
use hermod_imap::SpecialUse;
use hermod_mime::ReplyKind;
use hermod_protocol::{GeneralSettings, Signature, SignaturePosition};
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
        invitation_calendar: None,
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

/// An identity using the signature `signature` (an id) for new mail and answers.
fn identity(email: &str, name: &str, signature: &str, default: bool) -> IdentityConfig {
    IdentityConfig {
        account: account_id(),
        name: Some(name.to_owned()),
        email: email.to_owned(),
        signature: None,
        new_mail_signature: Some(signature.to_owned()),
        reply_signature: Some(signature.to_owned()),
        default,
    }
}

fn signature(id: &str, name: &str, text: &str) -> Signature {
    Signature {
        id: id.to_owned(),
        name: name.to_owned(),
        text: text.to_owned(),
    }
}

fn signatures() -> Vec<Signature> {
    vec![
        signature("me", "Personal", "Me, personally"),
        signature("sales", "Sales", "The sales team"),
    ]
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
            identity("me@example.org", "Me", "me", true),
            identity("sales@example.org", "Sales team", "sales", false),
        ])
        .with_signatures(signatures());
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
    assert_eq!(identities[0].reply_signature, None);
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
    usable[0].name = Some("Me".to_owned());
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

#[tokio::test]
async fn a_plain_text_signature_is_not_read_as_markdown() {
    let setup = Setup::new().await;
    let saved = setup
        .engine
        .set_signatures(vec![
            signature("sales", "Sales", "*Sales* team\n# 1 in [town]\n"),
            signature("", "Short", "S."),
        ])
        .await
        .expect("saved");
    assert_eq!(saved[1].id, "s1", "a new signature gets an id");
    assert_eq!(saved[0].text, "*Sales* team\n# 1 in [town]");
    // The removed one is no identity's any more.
    let identities = setup.engine.identities(&account_id()).expect("identities");
    assert_eq!(identities[0].new_mail_signature, None);
    assert_eq!(identities[1].reply_signature.as_deref(), Some("sales"));
    let reply = setup
        .engine
        .reply_draft(setup.offer().await, ReplyKind::Reply)
        .await
        .expect("reply");
    assert!(
        reply
            .body_markdown
            .ends_with("\n-- \n\\*Sales\\* team  \n\\# 1 in \\[town]\n"),
        "{}",
        reply.body_markdown
    );
    // An identity cannot name a signature that does not exist.
    let mut changed = identities;
    changed[0].reply_signature = Some("me".to_owned());
    assert!(
        setup
            .engine
            .set_identities(&account_id(), changed)
            .await
            .is_err()
    );
    // Neither a signature without a name.
    assert!(
        setup
            .engine
            .set_signatures(vec![signature("", " ", "x")])
            .await
            .is_err()
    );
    assert_eq!(setup.engine.signatures(), saved);
    setup.engine.shutdown().await;
}

/// An accounts file from before signatures had names: the identity's inline signature is a
/// named one once the engine opens it, answers carry it, and the file says so.
#[tokio::test]
async fn an_inline_signature_of_an_old_file_keeps_working() {
    let directory = TempDir::new().expect("temp dir");
    let file = directory.path().join("accounts.toml");
    let mut old = identity("sales@example.org", "Sales team", "x", false);
    old.new_mail_signature = None;
    old.reply_signature = None;
    let config = hermod_engine::Config {
        accounts: vec![account()],
        identities: vec![old],
        ..hermod_engine::Config::default()
    };
    config.save(&file).expect("saved");
    let text = std::fs::read_to_string(&file).expect("read");
    let text = text.replace(
        "email = \"sales@example.org\"",
        "email = \"sales@example.org\"\nsignature = \"The sales team\"",
    );
    std::fs::write(&file, text).expect("written");

    let server = FakeServer::new(CONDSTORE_MOVE_UIDPLUS);
    server.deliver(
        "INBOX",
        b"From: Bob <bob@example.org>\r\nTo: sales@example.org\r\n\
          Subject: Offer\r\nMessage-ID: <offer@example.org>\r\n\r\nYour price?\r\n",
    );
    let engine = Engine::from_config_file(
        &directory.path().join("data"),
        &file,
        FakeConnector(server),
        EngineSettings::default(),
    )
    .expect("open engine");
    assert_eq!(
        engine.signatures(),
        [signature("s1", "sales@example.org", "The sales team")]
    );
    let identity = &engine.identities(&account_id()).expect("identities")[0];
    assert_eq!(identity.new_mail_signature.as_deref(), Some("s1"));
    assert_eq!(identity.reply_signature.as_deref(), Some("s1"));
    engine.sync(&account_id()).await.expect("sync");
    let listed = engine
        .messages_named(&account_id(), "INBOX", 0, 10)
        .await
        .expect("messages");
    let reply = engine
        .reply_draft(MessageId(listed[0].id), ReplyKind::Reply)
        .await
        .expect("reply");
    assert!(reply.body_markdown.ends_with("\n-- \nThe sales team\n"));
    let saved = std::fs::read_to_string(&file).expect("read");
    assert!(saved.contains("[[signature]]") && saved.contains("reply_signature = \"s1\""));
    assert!(!saved.contains("\nsignature = "), "{saved}");
    engine.shutdown().await;
}
