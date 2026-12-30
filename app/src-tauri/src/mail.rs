//! What the commands do beyond calling the engine, generic over the engine's connector so
//! tests can run it against the fake server.

use crate::error::{CommandError, CommandResult};
use crate::passwords::SessionPasswords;
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Connector, Engine, FailedDraft, ImapServer,
    Incoming, MessageId, PasswordSource, PopServer, Protection, SendOptions, Sender, SmtpServer,
    compose_draft, draft_of, secrets, send_options,
};
use hermod_mime::{Draft, parse_mailboxes};
use hermod_protocol::{
    AddedAccount, AutocryptAdvice, ComposeDraft, DraftSigned, EncryptionSummary, LoginFailure,
    NewAccount, ProtectionScheme, RecipientKeyStatus, RemovalProgress, ReplyKind, SchemeChoice,
};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

pub(crate) fn account_id(id: &str) -> CommandResult<AccountId> {
    AccountId::new(id).map_err(|error| CommandError::from(error.to_string()))
}

/// The addresses in the address lists (as typed in the compose window).
fn addresses_of(address_lists: &[String]) -> Vec<String> {
    address_lists
        .iter()
        .flat_map(|list| parse_mailboxes(list))
        .map(|mailbox| mailbox.email)
        .collect()
}

/// The encryption key (or certificate) in `scheme` of every address in the address lists, for
/// a message from `account`.
pub(crate) async fn recipient_keys<C: Connector>(
    engine: &Engine<C>,
    account: &str,
    scheme: ProtectionScheme,
    address_lists: &[String],
) -> CommandResult<Vec<RecipientKeyStatus>> {
    let addresses = addresses_of(address_lists);
    if addresses.is_empty() {
        return Ok(Vec::new());
    }
    Ok(engine
        .recipient_keys(&account_id(account)?, scheme, &addresses)
        .await?)
}

/// What Autocrypt suggests for a message from `account` to the address lists.
pub(crate) async fn autocrypt_advice<C: Connector>(
    engine: &Engine<C>,
    account: &str,
    address_lists: &[String],
) -> CommandResult<AutocryptAdvice> {
    let addresses = addresses_of(address_lists);
    if addresses.is_empty() {
        return Ok(AutocryptAdvice::default());
    }
    Ok(engine
        .autocrypt_advice(&account_id(account)?, &addresses)
        .await?)
}

/// Which scheme a message from `account` to the address lists uses, or that the user chooses.
pub(crate) async fn scheme_choice<C: Connector>(
    engine: &Engine<C>,
    account: &str,
    address_lists: &[String],
) -> CommandResult<SchemeChoice> {
    Ok(engine
        .scheme_choice(&account_id(account)?, &addresses_of(address_lists))
        .await?)
}

/// The compose window's fields for answering or forwarding the message. It starts signed and
/// encrypted as the account does by default, and encrypted in any case if the message was.
pub(crate) async fn reply_draft<C: Connector>(
    engine: &Engine<C>,
    id: i64,
    kind: ReplyKind,
) -> CommandResult<ComposeDraft> {
    let message = MessageId(id);
    let shown = engine.message(message).await?;
    let defaults = engine.default_protection(&account_id(&shown.account)?)?;
    let was_encrypted = matches!(
        shown.security.encryption,
        EncryptionSummary::Decrypted | EncryptionSummary::Locked { .. }
    );
    let draft = engine.reply_draft(message, kind).await?;
    let options = SendOptions {
        original: Some((message, kind)),
        protection: Protection {
            // Answered in the scheme the message was encrypted with.
            scheme: shown.security.encryption_scheme.unwrap_or(defaults.scheme),
            sign: defaults.sign,
            encrypt: defaults.encrypt || was_encrypted,
        },
        draft: None,
        unencrypted_chosen: false,
        signature: DraftSigned::AsAnswer,
    };
    Ok(answer_fields(shown.account, draft, options, was_encrypted))
}

/// The compose window's fields of a fresh answer or forward (`options` name the original):
/// from the identity the mail was sent to, as plain text without Bcc whatever the draft
/// says, and a forward keeps the files (of the decrypted content for encrypted mail).
fn answer_fields(
    account: String,
    draft: Draft,
    options: SendOptions,
    original_encrypted: bool,
) -> ComposeDraft {
    let mut fields = compose_draft(account, draft, options);
    fields.bcc = String::new();
    fields.html_alternative = false;
    if let Some(original) = &mut fields.original {
        original.encrypted = original_encrypted;
    }
    fields
}

/// The compose window's fields of refused mail, to edit and send it again.
pub(crate) async fn failed_mail_draft<C: Connector>(
    engine: &Engine<C>,
    id: i64,
) -> CommandResult<ComposeDraft> {
    let draft = engine.failed_mail_draft(id).await?;
    Ok(compose_draft_of(draft, Some(id)))
}

/// The compose window's fields of mail taken back from the outbox; `replaces_failed` names
/// the refused mail it is an edit of. Its signature is looked for in the text, and its
/// original counts as unencrypted (encrypted mail cannot be edited).
pub(crate) fn compose_draft_of(failed: FailedDraft, replaces_failed: Option<i64>) -> ComposeDraft {
    let FailedDraft {
        account,
        draft,
        options,
    } = failed;
    ComposeDraft {
        replaces_failed,
        signed: DraftSigned::InText,
        ..compose_draft(account.to_string(), draft, options)
    }
}

/// `draft` with the account's signing and encryption defaults on top of what it asks for, so
/// a compose window starts no weaker than the account wants, whatever opened it (New, a
/// `mailto:` link, an undone send). A new message takes the account's scheme. Nothing is
/// turned off, and encryption the user turned off stays off.
pub(crate) fn with_protection_defaults<C: Connector>(
    engine: &Engine<C>,
    mut draft: ComposeDraft,
) -> ComposeDraft {
    let Ok(account) = account_id(&draft.account) else {
        // No sending account (the window says so): nothing to follow.
        return draft;
    };
    let fresh = draft.draft.is_none() && draft.replaces_failed.is_none();
    if fresh
        && draft.original.is_none()
        && !(draft.sign || draft.encrypt)
        && let Ok(defaults) = engine.default_protection(&account)
    {
        draft.scheme = defaults.scheme;
    }
    if let Ok(defaults) = engine.default_protection_in(&account, Some(draft.scheme)) {
        add_protection_defaults(&mut draft, defaults, fresh);
    }
    draft
}

/// Adds `defaults` to `draft`: signing only to a new one (a saved draft keeps the user's),
/// encryption unless the user turned it off.
fn add_protection_defaults(draft: &mut ComposeDraft, defaults: Protection, fresh: bool) {
    draft.sign |= fresh && defaults.sign;
    draft.encrypt |= defaults.encrypt && draft.encryption_choice.is_automatic();
}

/// Queues the message for sending (it goes out at once when online, after the undo window); a
/// reply or forward marks its original once sent. Returns the action for `undo_send`.
pub(crate) async fn send<C: Connector>(
    engine: &Engine<C>,
    compose: ComposeDraft,
) -> CommandResult<i64> {
    let account = account_id(&compose.account)?;
    let options = send_options(&compose);
    let sent = match compose.replaces_failed {
        Some(failed) => {
            engine
                .send_edited_failed_mail(failed, &account, draft_of(compose), options)
                .await
        }
        None => engine.send(&account, draft_of(compose), options).await,
    };
    Ok(sent?.0)
}

/// Logs in to the servers of an account that is not added yet, with the typed password; nothing
/// is saved. Returns the login that failed, if one did. A taken name is said first, as the
/// logins take a while.
pub(crate) async fn check_account_login<C: Connector>(
    engine: &Engine<C>,
    new: &NewAccount,
) -> CommandResult<Option<LoginFailure>> {
    let account = account_config(new)?;
    engine.check_new_id(&account.id)?;
    Ok(engine.check_login(&account, &new.password).await.err())
}

/// Tries the logins of the account `new.id` as edited (see [`update_account`]), with the typed
/// password or, if that is empty, the stored one; nothing is saved. Returns the login that
/// failed, if one did. An edit that changes nothing about the logins needs no server, nor does
/// one of an account whose password is not known.
pub(crate) async fn check_account_edit<C: Connector>(
    engine: &Engine<C>,
    passwords: &SessionPasswords,
    new: &NewAccount,
) -> CommandResult<Option<LoginFailure>> {
    let (current, account) = edited_account(engine, new)?;
    let password = if !new.password.is_empty() {
        new.password.clone()
    } else if incoming_login(&current) == incoming_login(&account) && current.smtp == account.smtp {
        return Ok(None);
    } else if let Ok(stored) = passwords.password(&account.id) {
        stored
    } else {
        return Ok(None);
    };
    Ok(engine.check_login(&account, &password).await.err())
}

/// The settings of the account `new.id` as they are and as the edit form changes them. Refused
/// if the password must be typed again first.
fn edited_account<C: Connector>(
    engine: &Engine<C>,
    new: &NewAccount,
) -> CommandResult<(AccountConfig, AccountConfig)> {
    let mut account = account_config(new)?;
    let current = engine
        .config()
        .accounts
        .into_iter()
        .find(|known| known.id == account.id)
        .ok_or_else(|| format!("no account {}", account.id))?;
    keep_unshown_settings(&mut account, &current);
    if new.password.is_empty() && password_goes_elsewhere(&current, &account) {
        return Err(PASSWORD_AGAIN.into());
    }
    Ok((current, account))
}

/// Where, how and as whom the account logs in to its incoming server.
fn incoming_login(account: &AccountConfig) -> (&str, u16, ConnectionSecurity, &str) {
    let (port, security) = match &account.incoming {
        Incoming::Imap(server) => (server.port, server.security),
        Incoming::Pop3(server) => (server.port, server.security),
    };
    (account.host(), port, security, account.username())
}

/// Adds the account to the running engine (which saves the accounts file) and its password to
/// the keyring (or, without one, for this session).
pub(crate) async fn add_account<C: Connector>(
    engine: &Engine<C>,
    passwords: &SessionPasswords,
    new: NewAccount,
) -> CommandResult<AddedAccount> {
    let account = account_config(&new)?;
    engine.add_account(account.clone()).await?;
    let keyring_error = keep_password(passwords, &account.id, new.password);
    account_added(engine, &account, keyring_error)
}

/// Changes the settings of the account `new.id` (an empty password keeps the stored one); its
/// `OpenPGP`, S/MIME and authentication settings stay as they are. A password must be typed
/// again before it goes to another server or user than before.
pub(crate) async fn update_account<C: Connector>(
    engine: &Engine<C>,
    passwords: &SessionPasswords,
    new: NewAccount,
) -> CommandResult<AddedAccount> {
    let _editing = ACCOUNT_EDIT.lock().await;
    let (current, account) = edited_account(engine, &new)?;
    let (keyring_error, backup) = keep_new_password(passwords, &account.id, new.password);
    if let Err(error) = engine.update_account(account.clone()).await {
        // An error after the new settings took effect (the store, watching) leaves them on.
        if engine.config().account(&account.id) == Some(&current) {
            return Err(restore_password(passwords, &account.id, backup, error.to_string()).into());
        }
        return Err(error.into());
    }
    account_added(engine, &account, keyring_error)
}

/// Serializes the edits that read an account's settings, change them and save them (the
/// account form, the security settings), so one never overwrites the other's change, and the
/// removal of an account, so a failed edit cannot put its password back after it is gone.
pub(crate) static ACCOUNT_EDIT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What an account's password was before an edit stored a new one.
pub(crate) struct PasswordBackup {
    /// The keyring entry; None if it could not be read (then it is not touched again).
    keyring: Result<Option<String>, ()>,
    session: crate::passwords::Snapshot,
}

/// Stores a typed `password` (nothing if empty) for the engine to log in with, and returns
/// the keyring error and what it replaced, for [`restore_password`] if the edit fails.
pub(crate) fn keep_new_password(
    passwords: &SessionPasswords,
    account: &AccountId,
    password: String,
) -> (Option<String>, Option<PasswordBackup>) {
    if password.is_empty() {
        return (None, None);
    }
    let backup = PasswordBackup {
        keyring: secrets::load_password(account).map_err(|_| ()),
        session: passwords.snapshot(account),
    };
    (keep_password(passwords, account, password), Some(backup))
}

/// Puts back the password a failed edit had replaced, so the old server keeps the old one;
/// only while the engine still has the old settings. Returns the edit's `error`, with the
/// keyring's if that refuses the old password.
pub(crate) fn restore_password(
    passwords: &SessionPasswords,
    account: &AccountId,
    backup: Option<PasswordBackup>,
    error: String,
) -> String {
    let Some(backup) = backup else { return error };
    passwords.restore(account, backup.session);
    let restored = match backup.keyring {
        Ok(Some(old)) => secrets::save_password(account, &old),
        Ok(None) => secrets::delete_password(account),
        Err(()) => Ok(()),
    };
    match restored {
        Ok(()) => error,
        Err(keyring) => format!(
            "{error}; the OS keyring may still hold the new password, as it refused to put \
             back the old one: {keyring}"
        ),
    }
}

/// Why an edit without a password is refused (see [`password_goes_elsewhere`]).
pub(crate) const PASSWORD_AGAIN: &str =
    "Type the password again: Hermod sends it to a new server or user only once you do.";

/// Puts back what the edit form does not show: the security settings, the calendar for
/// invitations (it has its own command), and a connection
/// without TLS to a test server on this computer (only the accounts file sets that), which
/// stays while its server does. A new server always gets TLS or STARTTLS.
fn keep_unshown_settings(account: &mut AccountConfig, current: &AccountConfig) {
    account.openpgp = current.openpgp.clone();
    account.smime = current.smime.clone();
    account.authentication = current.authentication.clone();
    account
        .invitation_calendar
        .clone_from(&current.invitation_calendar);
    match (&mut account.incoming, &current.incoming) {
        (Incoming::Imap(new), Incoming::Imap(old)) => {
            keep_plain_loopback(&mut new.security, &new.host, old.security, &old.host);
        }
        (Incoming::Pop3(new), Incoming::Pop3(old)) => {
            keep_plain_loopback(&mut new.security, &new.host, old.security, &old.host);
        }
        _ => {}
    }
    if let (Some(new), Some(old)) = (&mut account.smtp, &current.smtp) {
        keep_plain_loopback(&mut new.security, &new.host, old.security, &old.host);
    }
}

fn keep_plain_loopback(
    security: &mut ConnectionSecurity,
    host: &str,
    old_security: ConnectionSecurity,
    old_host: &str,
) {
    if old_security == ConnectionSecurity::InsecurePlainLoopback && same_host(host, old_host) {
        *security = old_security;
    }
}

/// Whether the changed account would log in somewhere the stored password never went: another
/// incoming server or user, or another (or a first) SMTP server or user.
fn password_goes_elsewhere(current: &AccountConfig, changed: &AccountConfig) -> bool {
    let incoming =
        !same_host(current.host(), changed.host()) || current.username() != changed.username();
    let smtp = changed.smtp.as_ref().is_some_and(|new| {
        current
            .smtp
            .as_ref()
            .is_none_or(|old| !same_host(&old.host, &new.host) || old.username != new.username)
    });
    incoming || smtp
}

/// Host names compared as DNS does: without case or a trailing dot.
pub(crate) fn same_host(one: &str, other: &str) -> bool {
    let normal = |host: &str| host.trim().trim_end_matches('.').to_ascii_lowercase();
    normal(one) == normal(other)
}

/// The accounts being removed, by id, with how far the removal is (the page polls it).
static REMOVALS: LazyLock<Mutex<HashMap<String, RemovalProgress>>> = LazyLock::new(Mutex::default);

/// How far removing the account `id` is; None if it is not being removed.
pub(crate) fn removal_progress(id: &str) -> Option<RemovalProgress> {
    REMOVALS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(id.trim())
        .copied()
}

/// Forgets the progress of a removal when it ends, however it ends.
struct RemovalDone(String);

impl Drop for RemovalDone {
    fn drop(&mut self) {
        REMOVALS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// Removes the (mail or DAV) account with everything stored for it and its password; the
/// engine does it in steps, and [`removal_progress`] tells how far it is meanwhile.
pub(crate) async fn remove_account<C: Connector>(
    engine: &Engine<C>,
    passwords: &SessionPasswords,
    id: &str,
) -> CommandResult<()> {
    let _editing = ACCOUNT_EDIT.lock().await;
    let id = account_id(id)?;
    let key = id.to_string();
    let _done = RemovalDone(key.clone());
    let removed = engine
        .remove_account_with_progress(&id, move |progress| {
            REMOVALS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key.clone(), progress);
        })
        .await;
    passwords.forget(&id);
    Ok(removed?)
}

/// Stores the password in the keyring and for this session; the keyring's error, if any.
pub(crate) fn keep_password(
    passwords: &SessionPasswords,
    account: &AccountId,
    password: String,
) -> Option<String> {
    let keyring_error = secrets::save_password(account, &password)
        .err()
        .map(|error| error.to_string());
    passwords.remember(account.clone(), password);
    keyring_error
}

fn account_added<C: Connector>(
    engine: &Engine<C>,
    account: &AccountConfig,
    keyring_error: Option<String>,
) -> CommandResult<AddedAccount> {
    let summary = engine
        .accounts()
        .into_iter()
        .find(|summary| summary.id == account.id.to_string())
        .ok_or_else(|| format!("account {} vanished", account.id))?;
    Ok(AddedAccount {
        account: summary,
        keyring_error,
    })
}

fn account_config(new: &NewAccount) -> CommandResult<AccountConfig> {
    let host = new.host.trim();
    let username = new.username.trim();
    if host.is_empty() || username.is_empty() {
        return Err("server and user name are required".into());
    }
    let incoming = match new.pop3 {
        None => Incoming::Imap(ImapServer {
            host: host.to_owned(),
            port: new.port,
            security: security(new.starttls),
            username: username.to_owned(),
        }),
        Some(options) => Incoming::Pop3(PopServer {
            host: host.to_owned(),
            port: new.port,
            security: security(new.starttls),
            username: username.to_owned(),
            leave_on_server: options.leave_on_server,
            // Only with leave on server, and never "after 0 days" (that is: not left on it).
            delete_after_days: options
                .delete_after_days
                .filter(|days| options.leave_on_server && *days > 0),
            delete_when_deleted_locally: options.leave_on_server
                && options.delete_when_deleted_locally,
        }),
    };
    Ok(AccountConfig {
        id: account_id(new.id.trim())?,
        incoming,
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
        smtp: non_empty(&new.smtp_host).map(|smtp_host| SmtpServer {
            host: smtp_host,
            port: new.smtp_port,
            security: security(new.smtp_starttls),
            username: non_empty(&new.smtp_username).unwrap_or_else(|| username.to_owned()),
        }),
        sender: non_empty(&new.email).map(|email| Sender {
            name: non_empty(&new.display_name),
            email,
        }),
    })
}

fn security(starttls: bool) -> ConnectionSecurity {
    if starttls {
        ConnectionSecurity::StartTls
    } else {
        ConnectionSecurity::Tls
    }
}

fn non_empty(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_engine::fake::{FakeConnector, FakeServer, PLAIN};
    use hermod_engine::{Config, EngineSettings, MailboxId, PassphrasePrompt};
    use hermod_mime::Mailbox;
    use hermod_protocol::{DisplayMessage, DraftOrigin, EncryptionChoice, LoginServer};
    use hermod_protocol::{SearchRequest, SearchScope, SearchSort};
    use tempfile::TempDir;

    fn mail(subject: &str) -> Vec<u8> {
        format!(
            "From: Alice <alice@example.org>\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
             Message-ID: <{subject}@example.org>\r\n\r\nabout {subject}\r\n"
        )
        .into_bytes()
    }

    fn new_account() -> NewAccount {
        NewAccount {
            id: " work ".to_owned(),
            host: "imap.example.org".to_owned(),
            port: 143,
            starttls: true,
            username: "me".to_owned(),
            password: "secret".to_owned(),
            email: "me@example.org".to_owned(),
            display_name: String::new(),
            smtp_host: "smtp.example.org".to_owned(),
            smtp_port: 587,
            smtp_starttls: true,
            smtp_username: String::new(),
            pop3: None,
        }
    }

    /// [`new_account`] under another id.
    fn account_named(id: &str) -> NewAccount {
        NewAccount {
            id: id.to_owned(),
            ..new_account()
        }
    }

    struct Setup {
        directory: TempDir,
        server: FakeServer,
        engine: Engine<FakeConnector>,
        passwords: SessionPasswords,
    }

    impl Setup {
        fn new() -> Self {
            crate::passwords::use_mock_keyring();
            let directory = TempDir::new().unwrap();
            let server = FakeServer::new(PLAIN);
            let engine = Engine::from_config_file(
                &directory.path().join("data"),
                &directory.path().join("accounts.toml"),
                FakeConnector(server.clone()),
                EngineSettings::default(),
            )
            .unwrap();
            Self {
                directory,
                server,
                engine,
                passwords: SessionPasswords::new(|_| {}),
            }
        }

        fn config_file(&self) -> std::path::PathBuf {
            self.directory.path().join("accounts.toml")
        }

        async fn add(&self, new: NewAccount) -> CommandResult<AddedAccount> {
            add_account(&self.engine, &self.passwords, new).await
        }
    }

    /// Nothing of an account whose login failed is left.
    fn assert_not_added(setup: &Setup, id: &str) {
        let id = account_id(id).unwrap();
        assert_eq!(setup.engine.accounts().len(), 0);
        let saved = Config::load(&setup.config_file()).unwrap();
        assert_eq!(saved.accounts.len(), 0);
        assert_eq!(secrets::load_password(&id).unwrap(), None);
        assert_eq!(setup.passwords.typed(&id), None);
        assert_eq!(setup.passwords.missing(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn checking_the_logins_of_an_account_saves_nothing() {
        let setup = Setup::new();
        let new = account_named("mistyped");
        let check = || check_account_login(&setup.engine, &new);

        setup.server.require_imap_password("another");
        let failure = check().await.unwrap().expect("refused");
        assert_eq!(failure.server, LoginServer::Incoming);
        assert!(failure.refused);
        assert!(!failure.reason.contains("secret"), "{}", failure.reason);
        assert_not_added(&setup, "mistyped");

        setup.server.require_imap_password("secret");
        setup.server.require_smtp_password("another");
        let failure = check().await.unwrap().expect("refused");
        assert_eq!(failure.server, LoginServer::Sending);
        assert_not_added(&setup, "mistyped");

        setup.server.require_smtp_password("secret");
        assert_eq!(check().await.unwrap(), None);
        assert_not_added(&setup, "mistyped");

        setup.add(new.clone()).await.unwrap();
        // The name is taken now: said without logging in anywhere.
        let asked = setup.server.checked_logins().len();
        assert!(check().await.is_err());
        assert_eq!(setup.server.checked_logins().len(), asked);
        setup.engine.shutdown().await;
    }

    #[tokio::test]
    async fn checking_an_edit_tries_the_changed_login_and_saves_nothing() {
        let setup = Setup::new();
        setup.add(account_named("edit-check")).await.unwrap();
        let id = account_id("edit-check").unwrap();
        let before = setup.engine.config();
        let stored = NewAccount {
            password: String::new(),
            ..account_named("edit-check")
        };
        let check = |edited: NewAccount| {
            let setup = &setup;
            async move { check_account_edit(&setup.engine, &setup.passwords, &edited).await }
        };
        setup.server.require_imap_password("another");

        // Nothing about the logins changes: no server is asked.
        let renamed = NewAccount {
            display_name: "Me".to_owned(),
            ..stored.clone()
        };
        assert_eq!(check(renamed).await.unwrap(), None);
        assert_eq!(setup.server.checked_logins().len(), 0);

        // The stored password is tried with the new port, a typed one always.
        let other_port = NewAccount {
            port: 1143,
            ..stored.clone()
        };
        let failure = check(other_port).await.unwrap().expect("refused");
        assert_eq!(failure.server, LoginServer::Incoming);
        assert!(failure.refused);
        let typed = |password: &str| NewAccount {
            password: password.to_owned(),
            ..stored.clone()
        };
        assert!(check(typed("mistyped")).await.unwrap().is_some());
        assert_eq!(check(typed("another")).await.unwrap(), None);

        // The stored password never goes to a new server, not even for the check.
        let asked = setup.server.checked_logins().len();
        let other_host = NewAccount {
            host: "imap.other.example".to_owned(),
            ..stored.clone()
        };
        let error = check(other_host).await.unwrap_err();
        assert!(error.contains("Type the password again"), "{error}");
        assert_eq!(setup.server.checked_logins().len(), asked);

        assert_eq!(setup.engine.config().accounts, before.accounts);
        assert_eq!(
            secrets::load_password(&id).unwrap().as_deref(),
            Some("secret")
        );
        assert_eq!(setup.passwords.typed(&id).as_deref(), Some("secret"));
        setup.engine.shutdown().await;
    }

    #[tokio::test]
    async fn a_failed_update_leaves_the_old_password() {
        let setup = Setup::new();
        setup.add(account_named("failing-edit")).await.unwrap();
        let id = account_id("failing-edit").unwrap();

        let mut changed = account_named("failing-edit");
        changed.password = "new-secret".to_owned();
        // The protocol cannot change, so the engine refuses.
        changed.pop3 = Some(hermod_protocol::PopOptions {
            leave_on_server: false,
            delete_after_days: None,
            delete_when_deleted_locally: false,
        });
        update_account(&setup.engine, &setup.passwords, changed)
            .await
            .unwrap_err();
        assert_eq!(
            secrets::load_password(&id).unwrap().as_deref(),
            Some("secret")
        );
        assert_eq!(setup.passwords.typed(&id).as_deref(), Some("secret"));
        setup.engine.shutdown().await;
    }

    #[tokio::test]
    async fn a_failed_update_deletes_the_keyring_entry_it_made() {
        let setup = Setup::new();
        setup.add(account_named("no-entry-edit")).await.unwrap();
        let id = account_id("no-entry-edit").unwrap();
        secrets::delete_password(&id).unwrap();

        let mut changed = account_named("no-entry-edit");
        changed.password = "new-secret".to_owned();
        changed.pop3 = Some(hermod_protocol::PopOptions {
            leave_on_server: false,
            delete_after_days: None,
            delete_when_deleted_locally: false,
        });
        update_account(&setup.engine, &setup.passwords, changed)
            .await
            .unwrap_err();
        assert_eq!(secrets::load_password(&id).unwrap(), None);
        setup.engine.shutdown().await;
    }

    #[tokio::test]
    async fn added_pop3_account_downloads_into_local_mailboxes() {
        let setup = Setup::new();
        setup.server.pop().deliver(&mail("postcard"));
        let new = NewAccount {
            id: "home".to_owned(),
            host: "pop.example.org".to_owned(),
            port: 995,
            starttls: false,
            pop3: Some(hermod_protocol::PopOptions {
                leave_on_server: false,
                delete_after_days: Some(30),
                delete_when_deleted_locally: true,
            }),
            ..new_account()
        };
        let added = setup.add(new).await.unwrap();
        assert!(added.account.pop3);
        let saved = Config::load(&setup.config_file()).unwrap();
        let server = saved.accounts[0].pop3().unwrap();
        // The deletion options only apply while mail is left on the server.
        assert!(!server.leave_on_server);
        assert_eq!(server.delete_after_days, None);
        assert!(!server.delete_when_deleted_locally);

        let home = account_id("home").unwrap();
        setup.engine.sync(&home).await.unwrap();
        let home_inbox = setup.engine.mailbox_named(&home, "INBOX").await.unwrap();
        let listed = setup.engine.messages(home_inbox, 0, 5).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(setup.server.pop().uidls().len(), 0);
        let names: Vec<String> = setup
            .engine
            .mailboxes(&home)
            .await
            .unwrap()
            .into_iter()
            .map(|mailbox| mailbox.name)
            .collect();
        assert_eq!(
            names,
            ["Archive", "Drafts", "INBOX", "Junk", "Sent", "Trash"]
        );
    }

    /// The work account's INBOX.
    async fn work_inbox<C: Connector>(engine: &Engine<C>) -> MailboxId {
        let work = account_id("work").unwrap();
        engine.mailbox_named(&work, "INBOX").await.unwrap()
    }

    /// The message for the reader.
    async fn message<C: Connector>(engine: &Engine<C>, id: i64) -> DisplayMessage {
        engine
            .open_message(MessageId(id), PassphrasePrompt::Never)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn an_update_names_an_account_of_its_kind_before_a_password_is_stored() {
        // An id of its own: the mock keyring is shared by every test of this binary, and
        // others store, update and delete the password of "work" in parallel.
        let setup = Setup::new();
        setup.add(account_named("kinds")).await.unwrap();
        let work = account_id("kinds").unwrap();
        let as_dav = hermod_protocol::NewDavAccount {
            id: "kinds".to_owned(),
            url: "https://cloud.example.org".to_owned(),
            username: "me".to_owned(),
            password: "not the mail password".to_owned(),
            contacts: true,
            calendars: true,
            invitations_by: hermod_protocol::InvitationsBy::default(),
        };
        let error = crate::dav::update_dav_account(&setup.engine, &setup.passwords, as_dav)
            .await
            .unwrap_err();
        assert!(error.contains("no DAV account kinds"), "{error}");
        assert_eq!(
            secrets::load_password(&work).unwrap().as_deref(),
            Some("secret"),
            "the mail account's password is untouched"
        );

        let mut unknown = account_named("kinds-other");
        unknown.password = "typed".to_owned();
        assert!(
            update_account(&setup.engine, &setup.passwords, unknown)
                .await
                .is_err()
        );
        assert_eq!(
            secrets::load_password(&account_id("kinds-other").unwrap()).unwrap(),
            None
        );
        setup.engine.shutdown().await;
    }

    #[tokio::test]
    async fn an_account_is_updated_and_removed_through_the_engine() {
        // Not "work": deleting its password would race the other tests' reads of it.
        let setup = Setup::new();
        setup.add(account_named("leaving")).await.unwrap();
        let work = account_id("leaving").unwrap();

        let mut changed = account_named("leaving");
        changed.display_name = "Me".to_owned();
        changed.password = String::new();
        update_account(&setup.engine, &setup.passwords, changed)
            .await
            .unwrap();
        let saved = Config::load(&setup.config_file()).unwrap();
        assert_eq!(
            saved.accounts[0].sender.as_ref().unwrap().name.as_deref(),
            Some("Me")
        );
        assert_eq!(
            secrets::load_password(&work).unwrap().as_deref(),
            Some("secret"),
            "an empty password keeps the stored one"
        );

        remove_account(&setup.engine, &setup.passwords, "leaving")
            .await
            .unwrap();
        let saved = Config::load(&setup.config_file()).expect("test setup");
        assert_eq!(saved.accounts.len(), 0);
        assert_eq!(secrets::load_password(&work).unwrap(), None);
        assert_eq!(setup.engine.accounts().len(), 0);
        assert!(
            remove_account(&setup.engine, &setup.passwords, "leaving")
                .await
                .is_err()
        );
        setup.engine.shutdown().await;
    }

    #[tokio::test]
    async fn server_settings_are_edited_and_a_new_server_needs_the_password_again() {
        let setup = Setup::new();
        setup.add(account_named("edited")).await.unwrap();
        let id = account_id("edited").unwrap();

        // Another server without the password: refused, nothing changes.
        let mut moved = account_named("edited");
        moved.password = String::new();
        moved.host = "imap.elsewhere.example".to_owned();
        let error = update_account(&setup.engine, &setup.passwords, moved.clone())
            .await
            .unwrap_err();
        assert_eq!(error, PASSWORD_AGAIN);
        let saved = Config::load(&setup.config_file()).unwrap();
        assert_eq!(saved.accounts[0].host(), "imap.example.org");

        // Security, ports and a separate SMTP user, on the same servers: no password needed.
        let mut tuned = account_named("edited");
        tuned.password = String::new();
        tuned.starttls = false;
        tuned.port = 993;
        tuned.smtp_starttls = false;
        tuned.smtp_port = 465;
        tuned.host = "IMAP.example.org.".to_owned();
        update_account(&setup.engine, &setup.passwords, tuned)
            .await
            .unwrap();
        let saved = Config::load(&setup.config_file()).unwrap();
        let smtp = saved.accounts[0].smtp.clone().unwrap();
        assert_eq!(
            (smtp.port, smtp.security, smtp.username.as_str()),
            (465, ConnectionSecurity::Tls, "me")
        );
        let mut other_user = account_named("edited");
        other_user.password = String::new();
        other_user.smtp_username = "submit@example.org".to_owned();
        assert_eq!(
            update_account(&setup.engine, &setup.passwords, other_user.clone())
                .await
                .unwrap_err(),
            PASSWORD_AGAIN
        );
        other_user.password = "new secret".to_owned();
        update_account(&setup.engine, &setup.passwords, other_user)
            .await
            .unwrap();
        let saved = Config::load(&setup.config_file()).unwrap();
        assert_eq!(
            saved.accounts[0].smtp.as_ref().unwrap().username,
            "submit@example.org"
        );
        let form = crate::settings::account_form(&setup.engine, "edited").unwrap();
        assert_eq!(form.smtp_username, "submit@example.org");

        // With the password typed, the new server is taken; the password is in the keyring,
        // never in the file.
        moved.password = "moved secret".to_owned();
        update_account(&setup.engine, &setup.passwords, moved)
            .await
            .unwrap();
        let text = std::fs::read_to_string(setup.config_file()).unwrap();
        assert!(text.contains("imap.elsewhere.example"), "{text}");
        assert!(!text.contains("secret"), "{text}");
        assert_eq!(
            secrets::load_password(&id).unwrap().as_deref(),
            Some("moved secret")
        );
        setup.engine.shutdown().await;
    }

    #[test]
    fn a_plain_test_connection_stays_only_while_its_server_does() {
        let plain = |host: &str| ImapServer {
            host: host.to_owned(),
            port: 10143,
            security: ConnectionSecurity::InsecurePlainLoopback,
            username: "me".to_owned(),
        };
        let mut current = account_config(&account_named("local")).unwrap();
        current.incoming = Incoming::Imap(plain("127.0.0.1"));
        // The form knows TLS and STARTTLS only.
        let mut edited = account_config(&account_named("local")).unwrap();
        edited.incoming = Incoming::Imap(ImapServer {
            security: ConnectionSecurity::Tls,
            ..plain("127.0.0.1")
        });
        keep_unshown_settings(&mut edited, &current);
        let Incoming::Imap(server) = &edited.incoming else {
            panic!("IMAP");
        };
        assert_eq!(server.security, ConnectionSecurity::InsecurePlainLoopback);

        let mut elsewhere = account_config(&account_named("local")).unwrap();
        elsewhere.incoming = Incoming::Imap(ImapServer {
            security: ConnectionSecurity::StartTls,
            ..plain("localhost")
        });
        keep_unshown_settings(&mut elsewhere, &current);
        let Incoming::Imap(server) = &elsewhere.incoming else {
            panic!("IMAP");
        };
        assert_eq!(server.security, ConnectionSecurity::StartTls);
        // An SMTP server that was TLS stays TLS.
        assert_eq!(
            elsewhere.smtp.as_ref().unwrap().security,
            ConnectionSecurity::StartTls
        );
    }

    #[test]
    fn provided_password_goes_to_the_keyring_and_replaces_an_old_one() {
        crate::passwords::use_mock_keyring();
        let passwords = SessionPasswords::new(|_| {});
        let id = AccountId::new("provided-password-test").unwrap();
        assert_eq!(keep_password(&passwords, &id, "old".to_owned()), None);
        assert_eq!(keep_password(&passwords, &id, "new".to_owned()), None);
        assert_eq!(secrets::load_password(&id).unwrap().as_deref(), Some("new"));
        assert_eq!(passwords.typed(&id).as_deref(), Some("new"));
    }

    #[tokio::test]
    async fn added_account_is_saved_and_synced() {
        let setup = Setup::new();
        for subject in ["one", "two", "three"] {
            setup.server.deliver("INBOX", &mail(subject));
        }
        let added = setup.add(new_account()).await.unwrap();
        assert_eq!(added.account.id, "work");
        assert_eq!(added.keyring_error, None);
        let saved = Config::load(&setup.config_file()).unwrap();
        assert_eq!(
            saved.accounts[0].incoming,
            Incoming::Imap(ImapServer {
                host: "imap.example.org".to_owned(),
                port: 143,
                security: ConnectionSecurity::StartTls,
                username: "me".to_owned(),
            })
        );
        let work = account_id("work").unwrap();
        assert_eq!(
            secrets::load_password(&work).unwrap().as_deref(),
            Some("secret")
        );
        assert!(setup.add(new_account()).await.is_err());

        setup.engine.sync(&work).await.unwrap();
        let inbox = setup.engine.mailboxes(&work).await.unwrap();
        assert_eq!(inbox[0].message_count, 3);
        let listed = setup
            .engine
            .messages(work_inbox(&setup.engine).await, 1, 5)
            .await
            .unwrap();
        assert_eq!(listed.len(), 2);
        let shown = message(&setup.engine, listed[0].id).await;
        assert!(shown.body_text.contains("about"), "{}", shown.body_text);
        setup.engine.shutdown().await;
    }

    #[tokio::test]
    async fn search_pages_continue_after_their_cursor() {
        let setup = Setup::new();
        for subject in ["alpha", "beta", "gamma"] {
            setup.server.deliver("INBOX", &mail(subject));
        }
        setup.add(new_account()).await.unwrap();
        setup
            .engine
            .sync(&account_id("work").unwrap())
            .await
            .unwrap();

        let mut request = SearchRequest {
            query: "about".to_owned(),
            scope: SearchScope::Account("work".to_owned()),
            sort: SearchSort::Date,
            after: None,
            limit: 10,
        };
        let hits = setup.engine.search_page(&request).await.unwrap();
        assert_eq!(hits.messages.len(), 3);
        assert_eq!(hits.next, None);
        request.limit = 1;
        let first = setup.engine.search_page(&request).await.unwrap();
        request.after = first.next;
        let second = setup.engine.search_page(&request).await.unwrap();
        assert_eq!(second.messages, hits.messages[1..2]);
        request.after = Some("not a cursor".to_owned());
        assert!(setup.engine.search_page(&request).await.is_err());
        setup.engine.shutdown().await;
    }

    #[tokio::test]
    async fn flag_reply_and_send_go_through_the_engine() {
        let setup = Setup::new();
        setup.server.add_mailbox("Sent");
        setup.server.deliver("INBOX", &mail("question"));
        setup.add(new_account()).await.unwrap();
        let work = account_id("work").unwrap();
        setup.engine.sync(&work).await.unwrap();
        let id = setup
            .engine
            .messages(work_inbox(&setup.engine).await, 0, 5)
            .await
            .unwrap()[0]
            .id;

        crate::triage::set_flags(&setup.engine, &[id], "\\Seen", true)
            .await
            .unwrap();
        assert_eq!(message(&setup.engine, id).await.flags, ["\\Seen"]);

        let mut draft = reply_draft(&setup.engine, id, ReplyKind::Reply)
            .await
            .unwrap();
        assert_eq!(draft.account, "work");
        assert_eq!(draft.to, "Alice <alice@example.org>");
        draft.bcc = "carol@example.org".to_owned();
        send(&setup.engine, draft).await.unwrap();
        setup.engine.sync(&work).await.unwrap();
        let sent = setup.server.sent_mail();
        assert_eq!(
            sent[0].recipients,
            ["alice@example.org", "carol@example.org"]
        );
        assert!(sent[0].raw.contains("In-Reply-To: <question@example.org>"));
        assert_eq!(
            message(&setup.engine, id).await.flags,
            ["\\Answered", "\\Seen"]
        );

        crate::triage::delete_messages(&setup.engine, &[id])
            .await
            .unwrap();
        assert_eq!(
            setup
                .engine
                .messages(work_inbox(&setup.engine).await, 0, 5)
                .await
                .unwrap(),
            []
        );
        setup.engine.shutdown().await;
    }

    /// A new message starts as the account protects mail, whatever opened its window (New, a
    /// `mailto:` link): an account that encrypts by default never starts one in clear. Only
    /// the user's own choice to send unencrypted stays, and a saved draft keeps its signing.
    #[tokio::test]
    async fn every_new_message_starts_with_the_accounts_protection_defaults() {
        let directory = TempDir::new().unwrap();
        let server = FakeServer::new(PLAIN);
        let mut account = account_config(&new_account()).unwrap();
        account.openpgp.sign_by_default = true;
        account.openpgp.encrypt_by_default = true;
        let engine = Engine::open(
            directory.path(),
            vec![account],
            FakeConnector(server.clone()),
            EngineSettings::default(),
        )
        .unwrap();
        let new = ComposeDraft {
            account: "work".to_owned(),
            to: "ann@example.org".to_owned(),
            ..ComposeDraft::default()
        };
        let opened = with_protection_defaults(&engine, new.clone());
        assert!(opened.sign && opened.encrypt);

        let declined = ComposeDraft {
            encryption_choice: EncryptionChoice::Unencrypted,
            ..new.clone()
        };
        assert!(!with_protection_defaults(&engine, declined).encrypt);
        let saved = ComposeDraft {
            draft: Some(3),
            ..new
        };
        let reopened = with_protection_defaults(&engine, saved);
        assert!(reopened.encrypt && !reopened.sign);
        engine.shutdown().await;
    }

    /// Replies and forwards follow the account's signing and encryption defaults, like new
    /// messages.
    #[tokio::test]
    async fn a_reply_starts_with_the_accounts_protection_defaults() {
        let directory = TempDir::new().unwrap();
        let server = FakeServer::new(PLAIN);
        server.deliver("INBOX", &mail("question"));
        let mut account = account_config(&new_account()).unwrap();
        account.openpgp.sign_by_default = true;
        account.openpgp.encrypt_by_default = true;
        let engine = Engine::open(
            directory.path(),
            vec![account],
            FakeConnector(server.clone()),
            EngineSettings::default(),
        )
        .unwrap();
        engine.sync(&account_id("work").unwrap()).await.unwrap();
        let id = engine
            .messages(work_inbox(&engine).await, 0, 5)
            .await
            .unwrap()[0]
            .id;
        for kind in [ReplyKind::Reply, ReplyKind::Forward] {
            let draft = reply_draft(&engine, id, kind).await.unwrap();
            assert!(draft.sign && draft.encrypt, "{kind:?}");
        }
        engine.shutdown().await;
    }

    /// A forward keeps the files; one of encrypted mail starts encrypted even where the
    /// account does not encrypt by default (the compose window warns before it goes out
    /// unencrypted).
    #[tokio::test]
    async fn a_forward_keeps_its_files_and_encrypted_mail_is_forwarded_encrypted() {
        let directory = TempDir::new().unwrap();
        let server = FakeServer::new(PLAIN);
        server.deliver(
            "INBOX",
            b"From: ann@example.org\r\nSubject: Plan\r\n\
              Content-Type: multipart/mixed; boundary=b\r\n\r\n\
              --b\r\nContent-Type: text/plain\r\n\r\nAttached.\r\n\
              --b\r\nContent-Type: application/pdf\r\n\
              Content-Disposition: attachment; filename=plan.pdf\r\n\r\n%PDF\r\n--b--\r\n",
        );
        server.deliver(
            "INBOX",
            b"From: ann@example.org\r\nSubject: Secret\r\n\
              Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=e\r\n\r\n\
              --e\r\nContent-Type: application/pgp-encrypted\r\n\r\nVersion: 1\r\n\
              --e\r\nContent-Type: application/octet-stream\r\n\r\n\
              -----BEGIN PGP MESSAGE-----\r\nxyz\r\n-----END PGP MESSAGE-----\r\n--e--\r\n",
        );
        let account = account_config(&new_account()).unwrap();
        let engine = Engine::open(
            directory.path(),
            vec![account],
            FakeConnector(server.clone()),
            EngineSettings::default(),
        )
        .unwrap();
        engine.sync(&account_id("work").unwrap()).await.unwrap();
        let listed = engine
            .messages(work_inbox(&engine).await, 0, 5)
            .await
            .unwrap();
        let id_of = |subject: &str| {
            listed
                .iter()
                .find(|message| message.subject.as_deref() == Some(subject))
                .unwrap()
                .id
        };

        let plain = reply_draft(&engine, id_of("Plan"), ReplyKind::Forward)
            .await
            .unwrap();
        assert_eq!(plain.attachments.len(), 1);
        assert_eq!(plain.attachments[0].filename, "plan.pdf");
        assert_eq!(plain.attachments[0].data, b"%PDF");
        assert!(!plain.encrypt);
        let reply = reply_draft(&engine, id_of("Plan"), ReplyKind::Reply)
            .await
            .unwrap();
        assert_eq!(reply.attachments, []);

        let secret = reply_draft(&engine, id_of("Secret"), ReplyKind::Forward)
            .await
            .unwrap();
        assert!(secret.encrypt);
        assert!(!secret.body_markdown.contains("PGP MESSAGE"));
        assert_eq!(secret.attachments, []);
        engine.shutdown().await;
    }

    /// A draft with every field set, Bcc and the HTML alternative too.
    fn full_draft() -> Draft {
        let mailbox = |email: &str| Mailbox {
            name: None,
            email: email.to_owned(),
        };
        Draft {
            from: Some(Mailbox {
                name: Some("Me".to_owned()),
                email: "me@example.org".to_owned(),
            }),
            to: vec![mailbox("ann@example.org")],
            cc: vec![mailbox("carol@example.org")],
            bcc: vec![mailbox("bob@example.org")],
            subject: "Plan".to_owned(),
            body_markdown: "Text".to_owned(),
            html_alternative: true,
            attachments: Vec::new(),
            in_reply_to: Some("plan@example.org".to_owned()),
            references: vec!["plan@example.org".to_owned()],
        }
    }

    /// Options of a saved or sent forward, every one away from its default.
    fn forward_options() -> SendOptions {
        SendOptions {
            original: Some((MessageId(7), ReplyKind::Forward)),
            protection: Protection {
                scheme: ProtectionScheme::Smime,
                sign: true,
                encrypt: false,
            },
            draft: Some(3),
            unencrypted_chosen: true,
            signature: DraftSigned::OwnBlock(1),
        }
    }

    /// Unlike refused or saved mail, a fresh answer starts without Bcc and as plain text
    /// whatever the draft says, and its original's encryption is the message's.
    #[test]
    fn an_answer_starts_without_bcc_as_plain_text() {
        let options = SendOptions {
            original: Some((MessageId(7), ReplyKind::Reply)),
            draft: None,
            unencrypted_chosen: false,
            signature: DraftSigned::AsAnswer,
            ..forward_options()
        };
        let fields = answer_fields("work".to_owned(), full_draft(), options, true);
        assert_eq!((fields.bcc.as_str(), fields.html_alternative), ("", false));
        assert_eq!(
            fields.original,
            Some(DraftOrigin {
                message: 7,
                kind: ReplyKind::Reply,
                encrypted: true,
            })
        );
        assert_eq!(fields.from.as_deref(), Some("me@example.org"));
        assert_eq!(fields.to, "ann@example.org");
        assert_eq!(fields.signed, DraftSigned::AsAnswer);
        assert_eq!((fields.draft, fields.replaces_failed), (None, None));
        assert_eq!(fields.encryption_choice, EncryptionChoice::Automatic);
        assert_eq!(fields.scheme, ProtectionScheme::Smime);
    }

    /// Refused mail keeps Bcc, the HTML alternative and its saved draft, names the mail it
    /// replaces, counts its original as unencrypted and looks for its signature in the text.
    #[test]
    fn refused_mail_keeps_its_fields_and_looks_for_its_signature() {
        let failed = FailedDraft {
            account: account_id("work").unwrap(),
            draft: full_draft(),
            options: forward_options(),
        };
        let fields = compose_draft_of(failed, Some(9));
        assert_eq!(fields.account, "work");
        assert_eq!(
            (fields.bcc.as_str(), fields.html_alternative),
            ("bob@example.org", true)
        );
        assert_eq!((fields.draft, fields.replaces_failed), (Some(3), Some(9)));
        assert_eq!(fields.signed, DraftSigned::InText);
        assert_eq!(
            fields.original,
            Some(DraftOrigin {
                message: 7,
                kind: ReplyKind::Forward,
                encrypted: false,
            })
        );
        assert_eq!(fields.encryption_choice, EncryptionChoice::Unencrypted);
        assert_eq!(
            (fields.scheme, fields.sign, fields.encrypt),
            (ProtectionScheme::Smime, true, false)
        );
    }

    #[tokio::test]
    async fn incomplete_account_is_rejected() {
        let setup = Setup::new();
        let mut new = new_account();
        new.host = " ".to_owned();
        assert!(setup.add(new).await.is_err());
        let mut new = new_account();
        new.id = String::new();
        assert!(setup.add(new).await.is_err());
        assert_eq!(setup.engine.accounts(), []);
    }
}
