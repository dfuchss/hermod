//! What the triage commands do: flag, move, delete, archive and junk several messages as one
//! action, take an action or a sent message back while the undo window holds it, and count
//! what waits for the server. Generic over the connector so tests run on the fake server.

use crate::mail::{CommandResult, account_id, compose_draft_of};
use hermod_engine::{ActionId, Connector, Engine, MailboxId, MessageId, UndoneSend};
use hermod_protocol::ComposeOpen;
use std::collections::BTreeMap;

fn ids(messages: &[i64]) -> Vec<MessageId> {
    messages.iter().copied().map(MessageId).collect()
}

fn plain(error: &hermod_engine::Error) -> String {
    error.to_string()
}

/// Sets (`set`) or clears `flag` on every message; undone by setting it back.
pub(crate) async fn set_flags<C: Connector>(
    engine: &Engine<C>,
    messages: &[i64],
    flag: &str,
    set: bool,
) -> CommandResult<i64> {
    engine
        .set_flags(&ids(messages), flag, set)
        .await
        .map(|action| action.0)
        .map_err(|error| plain(&error))
}

pub(crate) async fn move_messages<C: Connector>(
    engine: &Engine<C>,
    messages: &[i64],
    mailbox: i64,
) -> CommandResult<i64> {
    engine
        .move_messages(&ids(messages), MailboxId(mailbox))
        .await
        .map(|action| action.0)
        .map_err(|error| plain(&error))
}

/// Moves the messages to Trash, or deletes those already in there for good.
pub(crate) async fn delete_messages<C: Connector>(
    engine: &Engine<C>,
    messages: &[i64],
) -> CommandResult<i64> {
    engine
        .delete_messages(&ids(messages))
        .await
        .map(|action| action.0)
        .map_err(|error| plain(&error))
}

/// What deleting the messages would do: how many go for good, and how many of those no undo
/// brings back (the UI asks first then).
pub(crate) async fn delete_plan<C: Connector>(
    engine: &Engine<C>,
    messages: &[i64],
) -> CommandResult<(usize, usize)> {
    engine
        .delete_plan(&ids(messages))
        .await
        .map(|plan| (plan.for_good, plan.irreversible))
        .map_err(|error| plain(&error))
}

pub(crate) async fn archive_messages<C: Connector>(
    engine: &Engine<C>,
    messages: &[i64],
) -> CommandResult<i64> {
    engine
        .archive_messages(&ids(messages))
        .await
        .map(|action| action.0)
        .map_err(|error| plain(&error))
}

pub(crate) async fn junk_messages<C: Connector>(
    engine: &Engine<C>,
    messages: &[i64],
) -> CommandResult<i64> {
    engine
        .junk_messages(&ids(messages))
        .await
        .map(|action| action.0)
        .map_err(|error| plain(&error))
}

pub(crate) async fn undo<C: Connector>(engine: &Engine<C>, action: i64) -> CommandResult<()> {
    engine
        .undo(ActionId(action))
        .await
        .map_err(|error| plain(&error))
}

/// Takes sent mail back; it comes back as what the compose window opens: its fields, or for
/// encrypted mail its sealed draft (decrypted when the window opens it).
pub(crate) async fn undo_send<C: Connector>(
    engine: &Engine<C>,
    action: i64,
) -> CommandResult<ComposeOpen> {
    let undone = engine
        .undo_send(ActionId(action))
        .await
        .map_err(|error| plain(&error))?;
    Ok(match undone {
        UndoneSend::Fields(draft) => ComposeOpen::New(Box::new(compose_draft_of(*draft, None))),
        UndoneSend::Sealed(draft) => ComposeOpen::Saved(draft),
    })
}

/// Every message id of a mailbox, newest first (to select them all).
pub(crate) async fn message_ids<C: Connector>(
    engine: &Engine<C>,
    mailbox: i64,
) -> CommandResult<Vec<i64>> {
    let all = usize::try_from(i64::MAX).unwrap_or(usize::MAX);
    engine
        .messages(MailboxId(mailbox), 0, all)
        .await
        .map(|messages| messages.into_iter().map(|message| message.id).collect())
        .map_err(|error| plain(&error))
}

/// Local changes and outgoing mail waiting for the server, by mail account (only the accounts
/// with any).
pub(crate) async fn pending_changes<C: Connector>(
    engine: &Engine<C>,
) -> CommandResult<BTreeMap<String, usize>> {
    let mut pending = BTreeMap::new();
    for account in engine.accounts() {
        let count = engine
            .pending_operations(&account_id(&account.id)?)
            .await
            .map_err(|error| plain(&error))?;
        if count > 0 {
            pending.insert(account.id, count);
        }
    }
    Ok(pending)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_engine::fake::{CONDSTORE_MOVE_UIDPLUS, FakeConnector, FakeServer};
    use hermod_engine::{
        AccountConfig, AccountId, ConnectionSecurity, EngineSettings, ImapServer, Incoming,
    };
    use hermod_imap::SpecialUse;
    use std::time::Duration;
    use tempfile::TempDir;

    fn work() -> AccountId {
        AccountId::new("work").unwrap()
    }

    fn account() -> AccountConfig {
        AccountConfig {
            id: work(),
            incoming: Incoming::Imap(ImapServer {
                host: "imap.example.org".to_owned(),
                port: 993,
                security: ConnectionSecurity::Tls,
                username: "me".to_owned(),
            }),
            smtp: None,
            sender: None,
            openpgp: hermod_engine::OpenPgpSettings::default(),
            smime: hermod_engine::SmimeSettings::default(),
            authentication: hermod_engine::AuthenticationSettings::default(),
            invitation_calendar: None,
        }
    }

    fn mail(subject: &str) -> Vec<u8> {
        format!(
            "From: Alice <alice@example.org>\r\nSubject: {subject}\r\n\
             Message-ID: <{subject}@example.org>\r\n\r\nabout {subject}\r\n"
        )
        .into_bytes()
    }

    /// INBOX with `a`, `b` and `c`, an Archive and a Junk mailbox, and an hour to undo.
    async fn setup() -> (TempDir, Engine<FakeConnector>) {
        let directory = TempDir::new().unwrap();
        let server = FakeServer::new(CONDSTORE_MOVE_UIDPLUS);
        server.add_special_mailbox("Archives", SpecialUse::Archive);
        server.add_special_mailbox("Spam", SpecialUse::Junk);
        for subject in ["a", "b", "c"] {
            server.deliver("INBOX", &mail(subject));
        }
        let settings = EngineSettings {
            undo_window: Duration::from_hours(1),
            ..EngineSettings::default()
        };
        let engine = Engine::open(
            directory.path(),
            vec![account()],
            FakeConnector(server),
            settings,
        )
        .unwrap();
        engine.sync(&work()).await.unwrap();
        (directory, engine)
    }

    async fn count(engine: &Engine<FakeConnector>, mailbox: &str) -> usize {
        let id = engine.mailbox_named(&work(), mailbox).await.unwrap();
        message_ids(engine, id.0).await.unwrap().len()
    }

    #[tokio::test]
    async fn a_bulk_archive_and_junk_go_to_their_special_mailboxes_and_undo_as_one() {
        let (_directory, engine) = setup().await;
        let inbox = engine.mailbox_named(&work(), "INBOX").await.unwrap();
        let all = message_ids(&engine, inbox.0).await.unwrap();
        assert_eq!(all.len(), 3);

        let archived = archive_messages(&engine, &all[..2]).await.unwrap();
        junk_messages(&engine, &all[2..]).await.unwrap();
        assert_eq!(count(&engine, "Archives").await, 2);
        assert_eq!(count(&engine, "Spam").await, 1);
        assert_eq!(pending_changes(&engine).await.unwrap()["work"], 3);

        undo(&engine, archived).await.unwrap();
        assert_eq!(count(&engine, "INBOX").await, 2);
        assert_eq!(count(&engine, "Archives").await, 0);
        assert!(
            undo(&engine, archived)
                .await
                .unwrap_err()
                .starts_with("too late")
        );
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn the_delete_plan_counts_mail_deleted_for_good() {
        let (_directory, engine) = setup().await;
        let inbox = engine.mailbox_named(&work(), "INBOX").await.unwrap();
        let all = message_ids(&engine, inbox.0).await.unwrap();
        // No Trash on this server: deleting is for good, but held for the undo window.
        assert_eq!(delete_plan(&engine, &all).await.unwrap(), (3, 0));
        assert!(delete_plan(&engine, &[9999]).await.is_err());
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn a_flag_change_is_undone_by_setting_it_back() {
        let (_directory, engine) = setup().await;
        let inbox = engine.mailbox_named(&work(), "INBOX").await.unwrap();
        let all = message_ids(&engine, inbox.0).await.unwrap();
        set_flags(&engine, &all, "\\Flagged", true).await.unwrap();
        set_flags(&engine, &all, "\\Flagged", false).await.unwrap();
        for id in all {
            let flags = engine.message(MessageId(id)).await.unwrap().flags;
            assert_eq!(flags, Vec::<String>::new());
        }
        engine.shutdown().await;
    }
}
