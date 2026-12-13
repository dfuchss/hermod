//! What the DAV commands do: adding a DAV account (contacts and calendars) and the recipient
//! suggestions of the compose window. Generic over the connector, so tests run against the
//! fake servers.

use crate::mail::{
    ACCOUNT_EDIT, CommandResult, account_id, keep_new_password, keep_password, restore_password,
};
use crate::passwords::SessionPasswords;
use hermod_engine::{Connector, DavAccountConfig, Engine};
use hermod_protocol::{AddedDavAccount, NewDavAccount, RecipientSuggestion};

/// At most this many suggestions per query.
const MAX_SUGGESTIONS: usize = 8;

/// Adds the DAV account to the running engine (which saves the accounts file) and its
/// password to the keyring (or, without one, for this session).
pub(crate) async fn add_dav_account<C: Connector>(
    engine: &Engine<C>,
    passwords: &SessionPasswords,
    new: NewDavAccount,
) -> CommandResult<AddedDavAccount> {
    let account = dav_config(&new)?;
    engine
        .add_dav_account(account.clone())
        .await
        .map_err(|error| error.to_string())?;
    let keyring_error = keep_password(passwords, &account.id, new.password);
    dav_account_added(engine, &account, keyring_error).await
}

/// [`update_dav_account_as`] without discarding.
#[cfg(test)]
pub(crate) async fn update_dav_account<C: Connector>(
    engine: &Engine<C>,
    passwords: &SessionPasswords,
    new: NewDavAccount,
) -> CommandResult<AddedDavAccount> {
    update_dav_account_as(engine, passwords, new, false).await
}

/// Changes the settings of the DAV account `new.id` (an empty password keeps the stored one,
/// unless the server or user changes: the password must be typed again before it goes there).
/// An unchanged URL stays as the accounts file has it (a local test server's `http://` with
/// it); a new one must be `https://`. With `discard`, changes still waiting for the server of
/// the contacts or events it switches off are discarded instead of refusing the edit.
pub(crate) async fn update_dav_account_as<C: Connector>(
    engine: &Engine<C>,
    passwords: &SessionPasswords,
    new: NewDavAccount,
    discard: bool,
) -> CommandResult<AddedDavAccount> {
    let _editing = ACCOUNT_EDIT.lock().await;
    let id = account_id(new.id.trim())?;
    // Checked before the password is stored under the id: it may name a mail account.
    let current = engine
        .config()
        .dav
        .into_iter()
        .find(|known| known.id == id)
        .ok_or_else(|| format!("no DAV account {id}"))?;
    let account =
        if hermod_engine::normalized_url(&new.url) == hermod_engine::normalized_url(&current.url) {
            dav_config_with(&new, current.url.clone(), current.insecure_plain_loopback)?
        } else {
            dav_config(&new)?
        };
    // The engine keeps the choice of address books and calendars (the form has none), and
    // starts it afresh on another server by the same rule.
    let elsewhere = !account.same_server(&current);
    if new.password.is_empty() && elsewhere {
        return Err(crate::mail::PASSWORD_AGAIN.to_owned());
    }
    let (keyring_error, backup) = keep_new_password(passwords, &account.id, new.password);
    let updated = if discard {
        engine.update_dav_account_discarding(account.clone()).await
    } else {
        engine.update_dav_account(account.clone()).await
    };
    if let Err(error) = updated {
        // An error after the new settings took effect (the store, watching) leaves them on.
        if engine.config().dav_account(&account.id) == Some(&current) {
            return Err(restore_password(
                passwords,
                &account.id,
                backup,
                error.to_string(),
            ));
        }
        return Err(error.to_string());
    }
    // Only an edit that took effect starts what was declined for the account afresh.
    forget_declined(Some(&id.to_string()));
    dav_account_added(engine, &account, keyring_error).await
}

/// Accounts whose question about a redirect is open now: one window per account.
static ASKING: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
/// Accounts and the address the user declined: not offered again, whoever asks, until the
/// engine reports a redirect of the account anew ([`redirect_reported`]).
static DECLINED: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

/// The engine reported a redirect of `account` to `to`: what was declined for another address
/// is forgotten (the server moved on), what was declined for this one stays declined.
pub(crate) fn redirect_reported(account: &str, to: &str) {
    let to = hermod_engine::normalized_url(to);
    DECLINED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .retain(|(declined, address)| declined != account || *address == to);
}

/// Forgets what was declined for `account` (it was removed or edited), or for every account
/// (`None`: events were lost, so a new report may be among them).
pub(crate) fn forget_declined(account: Option<&str>) {
    DECLINED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .retain(|(declined, _)| account.is_some_and(|account| declined != account));
}

/// What the user is asked about: the address that waits, the URL of the account when it was
/// reported, and the question naming the address.
struct Asked {
    target: String,
    synced: String,
    question: String,
}

/// Marks the question about `account` open for as long as it lives.
struct Asking(String);

impl Asking {
    fn enter(account: &str) -> CommandResult<Self> {
        let mut open = ASKING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if open.iter().any(|asking| asking == account) {
            return Err("The question about this address is open already.".to_owned());
        }
        open.push(account.to_owned());
        Ok(Self(account.to_owned()))
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        ASKING
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|asking| *asking != self.0);
    }
}

/// What `confirm_dav_redirect` does: the address the account's discovery was redirected to,
/// `expected` being the one the user was shown, becomes its URL. With the same rule as an
/// account edit: a password goes to another server only if the user typed it again. The
/// consent does not come from the page (a script there could give it): `ask` shows the
/// question, naming the address as the backend knows it, in a window of its own, and says
/// whether the user agreed; one such window is open per account at a time, and a declined
/// address is not offered again until the engine reports it anew. The edit lock is not held
/// while the question is open (the engine checks again that the address still waits).
pub(crate) async fn confirm_dav_redirect<C: Connector, Ask, Answer>(
    engine: &Engine<C>,
    passwords: &SessionPasswords,
    (account, expected): (&str, &str),
    password: String,
    ask: Ask,
) -> CommandResult<()>
where
    Ask: FnOnce(String) -> Answer,
    Answer: std::future::Future<Output = bool>,
{
    let id = account_id(account.trim())?;
    let key = id.to_string();
    let asked = {
        let _editing = ACCOUNT_EDIT.lock().await;
        redirect_question(engine, &id, expected, &password)?
    };
    let _asking = Asking::enter(&key)?;
    if !ask(asked.question.clone()).await {
        DECLINED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((key, hermod_engine::normalized_url(&asked.target)));
        return Err("The address was not changed.".to_owned());
    }
    let _editing = ACCOUNT_EDIT.lock().await;
    // The page and the account may have changed while the question was open: the same checks
    // again, and the same address and URL as the user was asked about.
    let again = redirect_question(engine, &id, expected, &password)?;
    if (&again.target, &again.synced) != (&asked.target, &asked.synced) {
        return Err("the address changed, check again".to_owned());
    }
    let current = engine
        .config()
        .dav
        .into_iter()
        .find(|known| known.id == id)
        .ok_or_else(|| format!("no DAV account {id}"))?;
    let (_keyring_error, backup) = keep_new_password(passwords, &id, password);
    if let Err(error) = engine
        .confirm_dav_redirect(&id, (expected, &asked.synced))
        .await
    {
        if engine.config().dav_account(&id) == Some(&current) {
            return Err(restore_password(passwords, &id, backup, error.to_string()));
        }
        return Err(error.to_string());
    }
    Ok(())
}

/// The checks before the question and the question: the address that waits, as the backend
/// knows it.
fn redirect_question<C: Connector>(
    engine: &Engine<C>,
    id: &hermod_engine::AccountId,
    expected: &str,
    password: &str,
) -> CommandResult<Asked> {
    let current = engine
        .config()
        .dav
        .into_iter()
        .find(|known| known.id == *id)
        .ok_or_else(|| format!("no DAV account {id}"))?;
    let target = engine
        .pending_dav_redirect(id)
        .ok_or_else(|| "no redirect waits for your confirmation".to_owned())?;
    let normal = hermod_engine::normalized_url(&target);
    if hermod_engine::normalized_url(expected) != normal {
        return Err("the address changed, check again".to_owned());
    }
    if DECLINED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|(account, declined)| *account == id.to_string() && *declined == normal)
    {
        return Err(
            "You declined this address; it is offered again when the server sends you there anew."
                .to_owned(),
        );
    }
    if password.is_empty() && other_server(&current, &target) {
        return Err(crate::mail::PASSWORD_AGAIN.to_owned());
    }
    // An address that cannot be shown is not agreed to.
    let origin = origin_of(&target).ok_or_else(|| "The address cannot be shown.".to_owned())?;
    let question = format!(
        "Use {origin}?\n\nThe server of {id} sends its contacts and calendars to {origin}. \
         Your user name and password will be sent there.\n\nContinue only if you expect this."
    );
    Ok(Asked {
        target,
        synced: current.url,
        question,
    })
}

/// The scheme, host (in punycode, so a look-alike shows) and non-default port of `url`; None
/// if it does not parse or names no host.
fn origin_of(url: &str) -> Option<String> {
    let parsed = tauri::Url::parse(&hermod_engine::normalized_url(url)).ok()?;
    let host = parsed.host_str().filter(|host| !host.is_empty())?;
    Some(match parsed.port() {
        Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
        None => format!("{}://{host}", parsed.scheme()),
    })
}

/// Whether `target` is another server for `current` than its URL, by the engine's rule
/// ([`DavAccountConfig::same_server`]): the password then goes there only if typed again.
fn other_server(current: &DavAccountConfig, target: &str) -> bool {
    !current.same_server(&DavAccountConfig {
        url: target.to_owned(),
        ..current.clone()
    })
}

async fn dav_account_added<C: Connector>(
    engine: &Engine<C>,
    account: &DavAccountConfig,
    keyring_error: Option<String>,
) -> CommandResult<AddedDavAccount> {
    let summary = engine
        .dav_accounts()
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|summary| summary.id == account.id.to_string())
        .ok_or_else(|| format!("account {} vanished", account.id))?;
    Ok(AddedDavAccount {
        account: summary,
        keyring_error,
    })
}

fn dav_config(new: &NewDavAccount) -> CommandResult<DavAccountConfig> {
    if new.url.trim().is_empty() {
        return Err("server address and user name are required".to_owned());
    }
    let url = hermod_engine::normalized_url(&new.url);
    if !hermod_engine::is_https(&url) {
        return Err("Hermod syncs contacts and calendars over https:// only".to_owned());
    }
    dav_config_with(new, url, false)
}

/// The account `new` describes, at the (checked) `url`.
fn dav_config_with(
    new: &NewDavAccount,
    url: String,
    insecure_plain_loopback: bool,
) -> CommandResult<DavAccountConfig> {
    let username = new.username.trim();
    if username.is_empty() {
        return Err("server address and user name are required".to_owned());
    }
    if !new.contacts && !new.calendars {
        return Err("choose contacts, calendars or both".to_owned());
    }
    Ok(DavAccountConfig {
        id: account_id(new.id.trim())?,
        url,
        username: username.to_owned(),
        contacts: new.contacts,
        calendars: new.calendars,
        insecure_plain_loopback,
        collections: hermod_engine::DavCollections::default(),
        invitations_by: new.invitations_by,
    })
}

/// Recipients for what was typed: contacts first, then addresses from stored mail.
pub(crate) async fn suggest_recipients<C: Connector>(
    engine: &Engine<C>,
    query: &str,
) -> CommandResult<Vec<RecipientSuggestion>> {
    if query.trim().is_empty() {
        return Ok(Vec::new());
    }
    engine
        .recipient_suggestions(query, MAX_SUGGESTIONS)
        .await
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_engine::fake::{FakeConnector, FakeServer, PLAIN};
    use hermod_engine::{AccountId, EngineSettings, secrets};
    use tempfile::TempDir;

    fn new_account(url: &str) -> NewDavAccount {
        NewDavAccount {
            id: " cloud ".to_owned(),
            url: url.to_owned(),
            username: "ada".to_owned(),
            password: "app-password".to_owned(),
            contacts: true,
            calendars: true,
            invitations_by: hermod_protocol::InvitationsBy::default(),
        }
    }

    fn engine(directory: &TempDir) -> Engine<FakeConnector> {
        Engine::from_config_file(
            &directory.path().join("data"),
            &directory.path().join("accounts.toml"),
            FakeConnector(FakeServer::new(PLAIN)),
            EngineSettings::default(),
        )
        .unwrap()
    }

    const MOVED: &str = "https://dav.other.example/a/";

    /// An account whose discovery was redirected to [`MOVED`], with the password stored.
    async fn moved(
        directory: &TempDir,
        name: &str,
    ) -> (
        Engine<FakeConnector>,
        SessionPasswords,
        hermod_engine::fake::FakeDavServer,
        AccountId,
    ) {
        crate::passwords::use_mock_keyring();
        let dav = hermod_engine::fake::FakeDavServer::start("ada", "app-password").await;
        let engine = engine(directory);
        let passwords = SessionPasswords::new(|_| {});
        let id = AccountId::new(name).unwrap();
        keep_password(&passwords, &id, "app-password".to_owned());
        engine
            .add_dav_account(DavAccountConfig {
                id: id.clone(),
                url: dav.url(),
                username: "ada".to_owned(),
                contacts: true,
                calendars: false,
                insecure_plain_loopback: false,
                invitations_by: hermod_engine::InvitationsBy::default(),
                collections: hermod_engine::DavCollections::default(),
            })
            .await
            .unwrap();
        dav.set_dav_tree(false);
        dav.set_well_known_redirect(MOVED);
        engine.sync_dav(&id).await.unwrap_err();
        assert_eq!(engine.pending_dav_redirect(&id).as_deref(), Some(MOVED));
        (engine, passwords, dav, id)
    }

    #[tokio::test]
    async fn a_pending_redirect_to_a_new_server_needs_the_password_typed_again() {
        let directory = TempDir::new().unwrap();
        let (engine, passwords, dav, id) = moved(&directory, "moved-a").await;
        let error = confirm_dav_redirect(
            &engine,
            &passwords,
            ("moved-a", MOVED),
            String::new(),
            |_| async { true },
        )
        .await
        .unwrap_err();
        assert_eq!(error, crate::mail::PASSWORD_AGAIN);
        assert_eq!(engine.config().dav[0].url, dav.url());
        // The page's shown address must be the pending one.
        let error = confirm_dav_redirect(
            &engine,
            &passwords,
            ("moved-a", "https://dav.other.example/b/"),
            "typed".to_owned(),
            |_| async { true },
        )
        .await
        .unwrap_err();
        assert_eq!(error, "the address changed, check again");
        assert_eq!(
            secrets::load_password(&id).unwrap().as_deref(),
            Some("app-password")
        );
    }

    #[tokio::test]
    async fn the_native_question_names_the_address_and_declining_changes_nothing() {
        let directory = TempDir::new().unwrap();
        let (engine, passwords, dav, id) = moved(&directory, "moved-b").await;
        let asked = std::sync::Mutex::new(String::new());
        let error = confirm_dav_redirect(
            &engine,
            &passwords,
            ("moved-b", MOVED),
            "typed".to_owned(),
            |question| {
                *asked.lock().unwrap() = question;
                async {
                    // The edit lock is free while the question is open: this would wait for it.
                    let free = tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        ACCOUNT_EDIT.lock(),
                    )
                    .await;
                    assert!(free.is_ok(), "the edit lock is held during the question");
                    false
                }
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error, "The address was not changed.");
        let question = asked.lock().unwrap().clone();
        assert!(question.contains("https://dav.other.example"), "{question}");
        assert!(!question.contains("/a/"), "{question}");
        assert_eq!(engine.config().dav[0].url, dav.url());
        assert_eq!(
            secrets::load_password(&id).unwrap().as_deref(),
            Some("app-password")
        );
    }

    #[tokio::test]
    async fn a_declined_address_is_not_offered_again_until_another_is_reported() {
        let directory = TempDir::new().unwrap();
        let (engine, passwords, _dav, _id) = moved(&directory, "moved-e").await;
        let decline = |_: String| async { false };
        let error = confirm_dav_redirect(
            &engine,
            &passwords,
            ("moved-e", MOVED),
            "t".to_owned(),
            decline,
        )
        .await
        .unwrap_err();
        assert_eq!(error, "The address was not changed.");
        // A declined address is not offered again until the engine reports it anew.
        let error = confirm_dav_redirect(
            &engine,
            &passwords,
            ("moved-e", MOVED),
            "typed".to_owned(),
            |_| async { panic!("asked again") },
        )
        .await
        .unwrap_err();
        assert!(error.contains("You declined"), "{error}");
        // Reported for the same address again: still declined; for another: asked anew.
        redirect_reported("moved-e", MOVED);
        let error = confirm_dav_redirect(
            &engine,
            &passwords,
            ("moved-e", MOVED),
            "typed".to_owned(),
            |_| async { panic!("asked again") },
        )
        .await
        .unwrap_err();
        assert!(error.contains("You declined"), "{error}");
        redirect_reported("moved-e", "https://dav.other.example/c/");
        let error = confirm_dav_redirect(
            &engine,
            &passwords,
            ("moved-e", MOVED),
            "typed".to_owned(),
            |_| async { false },
        )
        .await
        .unwrap_err();
        assert_eq!(error, "The address was not changed.");
    }

    #[test]
    fn one_question_is_open_per_account_and_an_unshowable_address_is_not_asked() {
        let first = Asking::enter("asked").unwrap();
        assert!(Asking::enter("asked").is_err());
        assert!(Asking::enter("another").is_ok());
        drop(first);
        assert!(Asking::enter("asked").is_ok());
        assert_eq!(
            origin_of("https://dav.other.example:8443/x"),
            Some("https://dav.other.example:8443".to_owned())
        );
        assert_eq!(origin_of("https://exa mple/"), None);
        assert_eq!(origin_of("https://"), None);
    }

    #[tokio::test]
    async fn a_confirmed_redirect_moves_the_account_with_the_typed_password() {
        let directory = TempDir::new().unwrap();
        let (engine, passwords, _dav, id) = moved(&directory, "moved-c").await;
        confirm_dav_redirect(
            &engine,
            &passwords,
            ("moved-c", MOVED),
            "new-secret".to_owned(),
            |_| async { true },
        )
        .await
        .unwrap();
        assert_eq!(engine.config().dav[0].url, MOVED);
        assert_eq!(
            secrets::load_password(&id).unwrap().as_deref(),
            Some("new-secret")
        );
    }

    #[tokio::test]
    async fn the_password_is_put_back_when_the_confirmation_fails() {
        let directory = TempDir::new().unwrap();
        let (engine, passwords, dav, id) = moved(&directory, "moved-d").await;
        // While the question is open, the server sends discovery somewhere else: the address
        // the user agreed to is gone, and the engine refuses it.
        let (engine_ref, dav_ref, id_ref) = (&engine, &dav, &id);
        let error = confirm_dav_redirect(
            &engine,
            &passwords,
            ("moved-d", MOVED),
            "typed".to_owned(),
            |_| async move {
                dav_ref.set_well_known_redirect("https://dav.other.example/b/");
                let _ = engine_ref.sync_dav(id_ref).await;
                true
            },
        )
        .await
        .unwrap_err();
        assert!(error.contains("address changed"), "{error}");
        assert_eq!(engine.config().dav[0].url, dav.url());
        assert_eq!(
            secrets::load_password(&id).unwrap().as_deref(),
            Some("app-password")
        );
    }

    #[tokio::test]
    async fn an_address_nobody_reported_is_not_confirmed_whatever_password_comes_with_it() {
        crate::passwords::use_mock_keyring();
        let directory = TempDir::new().unwrap();
        let engine = engine(&directory);
        let passwords = SessionPasswords::new(|_| {});
        add_dav_account(&engine, &passwords, new_account("cloud.example.invalid"))
            .await
            .unwrap();
        for password in ["", "another-password"] {
            let error = confirm_dav_redirect(
                &engine,
                &passwords,
                ("cloud", "https://dav.other.example/"),
                password.to_owned(),
                |_| async { true },
            )
            .await
            .unwrap_err();
            assert_eq!(error, "no redirect waits for your confirmation");
        }
        let id = AccountId::new("cloud").unwrap();
        assert_eq!(
            secrets::load_password(&id).unwrap().as_deref(),
            Some("app-password")
        );
        assert_eq!(engine.config().dav[0].url, "https://cloud.example.invalid");
    }

    #[tokio::test]
    async fn an_added_dav_account_is_saved_without_its_password() {
        crate::passwords::use_mock_keyring();
        let directory = TempDir::new().unwrap();
        let engine = engine(&directory);
        let config_file = directory.path().join("accounts.toml");
        let passwords = SessionPasswords::new(|_| {});
        let added = add_dav_account(&engine, &passwords, new_account("cloud.example.invalid"))
            .await
            .unwrap();
        assert_eq!(added.account.id, "cloud");
        assert_eq!(added.account.url, "https://cloud.example.invalid");
        let text = std::fs::read_to_string(&config_file).unwrap();
        assert!(text.contains("[[dav]]"), "{text}");
        assert!(!text.contains("app-password"), "{text}");
        let id = AccountId::new("cloud").unwrap();
        assert_eq!(
            secrets::load_password(&id).unwrap().as_deref(),
            Some("app-password")
        );
        assert!(
            add_dav_account(
                &engine,
                &passwords,
                new_account("https://other.example.invalid")
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn plain_http_is_refused() {
        let directory = TempDir::new().unwrap();
        let error = add_dav_account(
            &engine(&directory),
            &SessionPasswords::new(|_| {}),
            new_account("http://cloud.example.invalid"),
        )
        .await
        .unwrap_err();
        assert!(error.contains("https://"), "{error}");
    }

    #[tokio::test]
    async fn an_account_without_contacts_and_calendars_is_refused() {
        let directory = TempDir::new().unwrap();
        let mut nothing = new_account("https://cloud.example.invalid");
        nothing.contacts = false;
        nothing.calendars = false;
        let error = add_dav_account(&engine(&directory), &SessionPasswords::new(|_| {}), nothing)
            .await
            .unwrap_err();
        assert!(error.contains("contacts, calendars or both"), "{error}");
    }

    /// A local test server's DAV account `dav-edit`, as only the accounts file sets it up.
    fn local_dav_account(directory: &TempDir) -> DavAccountConfig {
        let local = DavAccountConfig {
            id: AccountId::new("dav-edit").unwrap(),
            url: "http://127.0.0.1:10080/".to_owned(),
            username: "ada".to_owned(),
            contacts: true,
            calendars: true,
            insecure_plain_loopback: true,
            invitations_by: hermod_engine::InvitationsBy::default(),
            collections: hermod_engine::DavCollections {
                unsynced_calendars: vec!["/calendars/ada/holidays".to_owned()],
                default_address_book: Some("/addressbooks/ada/work".to_owned()),
                ..hermod_engine::DavCollections::default()
            },
        };
        hermod_engine::Config {
            dav: vec![local.clone()],
            ..hermod_engine::Config::default()
        }
        .save(&directory.path().join("accounts.toml"))
        .unwrap();
        local
    }

    fn edit_form(url: &str, username: &str, password: &str) -> NewDavAccount {
        NewDavAccount {
            id: "dav-edit".to_owned(),
            url: url.to_owned(),
            username: username.to_owned(),
            password: password.to_owned(),
            contacts: true,
            calendars: false,
            invitations_by: hermod_protocol::InvitationsBy::default(),
        }
    }

    #[tokio::test]
    async fn a_dav_edit_keeps_an_unchanged_url_and_wants_the_password_for_a_new_server() {
        crate::passwords::use_mock_keyring();
        let directory = TempDir::new().unwrap();
        let config_file = directory.path().join("accounts.toml");
        let local = local_dav_account(&directory);
        let engine = engine(&directory);
        let passwords = SessionPasswords::new(|_| {});
        let form = edit_form;

        // Only the calendars switched off: the local test server stays as the file has it, and
        // so does the choice of collections.
        update_dav_account(&engine, &passwords, form(&local.url, "ada", ""))
            .await
            .unwrap();
        let saved = hermod_engine::Config::load(&config_file).unwrap();
        assert_eq!(
            saved.dav[0],
            DavAccountConfig {
                calendars: false,
                ..local.clone()
            }
        );

        // Another server or user wants the password again; a new URL must be https.
        for (url, username) in [
            ("https://cloud.example.invalid", "ada"),
            (local.url.as_str(), "grace"),
        ] {
            let error = update_dav_account(&engine, &passwords, form(url, username, ""))
                .await
                .unwrap_err();
            assert_eq!(error, crate::mail::PASSWORD_AGAIN);
        }
        let error = update_dav_account(
            &engine,
            &passwords,
            form("http://127.0.0.1:10081/", "ada", "typed"),
        )
        .await
        .unwrap_err();
        assert!(error.contains("https://"), "{error}");
        update_dav_account(
            &engine,
            &passwords,
            form("https://cloud.example.invalid", "ada", "typed"),
        )
        .await
        .unwrap();
        let saved = hermod_engine::Config::load(&config_file).unwrap();
        assert_eq!(saved.dav[0].url, "https://cloud.example.invalid");
        assert!(!saved.dav[0].insecure_plain_loopback);
        // Another server has other collections.
        assert_eq!(
            saved.dav[0].collections,
            hermod_engine::DavCollections::default()
        );
        let text = std::fs::read_to_string(&config_file).unwrap();
        assert!(!text.contains("typed"), "{text}");
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn suggestions_need_something_typed() {
        let directory = TempDir::new().unwrap();
        let engine = engine(&directory);
        assert_eq!(suggest_recipients(&engine, "  ").await.unwrap(), Vec::new());
        assert_eq!(
            suggest_recipients(&engine, "ada").await.unwrap(),
            Vec::new()
        );
    }
}
