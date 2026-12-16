//! The settings screen's commands: the General preferences, an account's form for editing,
//! its sender identities and security settings, the named signatures and the pinned recipient
//! keys.

use crate::error::CommandResult;
use crate::mail::account_id;
use hermod_engine::{ConnectionSecurity, Connector, Engine, Incoming};
use hermod_protocol::{
    AccountSecurity, GeneralSettings, Identity, MailLayout, MessageSort, NewAccount, PinnedKey,
    PopOptions, ProtectionScheme, Signature,
};

pub(crate) async fn general_settings<C: Connector>(
    engine: &Engine<C>,
) -> CommandResult<GeneralSettings> {
    Ok(engine.general_settings().await?)
}

pub(crate) async fn set_general_settings<C: Connector>(
    engine: &Engine<C>,
    settings: GeneralSettings,
) -> CommandResult<()> {
    Ok(engine.set_general_settings(settings).await?)
}

pub(crate) async fn set_mail_layout<C: Connector>(
    engine: &Engine<C>,
    layout: MailLayout,
    list_height: Option<u32>,
    sidebar_width: Option<u32>,
    message_sort: MessageSort,
) -> CommandResult<()> {
    Ok(engine
        .set_mail_layout(layout, list_height, sidebar_width, message_sort)
        .await?)
}

/// The edit form of a mail account as it is configured, with an empty password (sending
/// it empty keeps the stored one).
pub(crate) fn account_form<C: Connector>(
    engine: &Engine<C>,
    account: &str,
) -> CommandResult<NewAccount> {
    let id = account_id(account)?;
    let config = engine
        .config()
        .accounts
        .into_iter()
        .find(|known| known.id == id)
        .ok_or_else(|| format!("no account {id}"))?;
    let starttls = |security: ConnectionSecurity| security == ConnectionSecurity::StartTls;
    let (host, port, security, username, pop3) = match &config.incoming {
        Incoming::Imap(server) => (
            &server.host,
            server.port,
            server.security,
            &server.username,
            None,
        ),
        Incoming::Pop3(server) => (
            &server.host,
            server.port,
            server.security,
            &server.username,
            Some(PopOptions {
                leave_on_server: server.leave_on_server,
                delete_after_days: server.delete_after_days,
                delete_when_deleted_locally: server.delete_when_deleted_locally,
            }),
        ),
    };
    let sender = config.sender.as_ref();
    Ok(NewAccount {
        id: id.to_string(),
        host: host.clone(),
        port,
        starttls: starttls(security),
        pop3,
        username: username.clone(),
        password: String::new(),
        email: sender.map_or_default(|sender| sender.email.clone()),
        display_name: sender
            .and_then(|sender| sender.name.clone())
            .unwrap_or_default(),
        smtp_host: config
            .smtp
            .as_ref()
            .map_or_default(|smtp| smtp.host.clone()),
        smtp_port: config.smtp.as_ref().map_or(587, |smtp| smtp.port),
        smtp_starttls: config
            .smtp
            .as_ref()
            .is_none_or(|smtp| starttls(smtp.security)),
        // Empty while it is the incoming user name, which it follows then.
        smtp_username: config
            .smtp
            .as_ref()
            .filter(|smtp| smtp.username != *username)
            .map_or_default(|smtp| smtp.username.clone()),
    })
}

pub(crate) async fn set_identities<C: Connector>(
    engine: &Engine<C>,
    account: &str,
    identities: Vec<Identity>,
) -> CommandResult<()> {
    Ok(engine
        .set_identities(&account_id(account)?, identities)
        .await?)
}

pub(crate) fn signatures<C: Connector>(engine: &Engine<C>) -> Vec<Signature> {
    engine.signatures()
}

/// Saves the named signatures; returns them as saved (new ones with their ids).
pub(crate) async fn set_signatures<C: Connector>(
    engine: &Engine<C>,
    signatures: Vec<Signature>,
) -> CommandResult<Vec<Signature>> {
    Ok(engine.set_signatures(signatures).await?)
}

pub(crate) fn account_security<C: Connector>(
    engine: &Engine<C>,
    account: &str,
) -> CommandResult<AccountSecurity> {
    Ok(engine.account_security(&account_id(account)?)?)
}

pub(crate) async fn set_account_security<C: Connector>(
    engine: &Engine<C>,
    account: &str,
    security: AccountSecurity,
) -> CommandResult<()> {
    let _editing = crate::mail::ACCOUNT_EDIT.lock().await;
    Ok(engine
        .set_account_security(&account_id(account)?, security)
        .await?)
}

pub(crate) async fn move_account<C: Connector>(
    engine: &Engine<C>,
    account: &str,
    direction: hermod_protocol::MoveDirection,
) -> CommandResult<()> {
    let _editing = crate::mail::ACCOUNT_EDIT.lock().await;
    Ok(engine
        .move_account(&account_id(account)?, direction)
        .await?)
}

pub(crate) async fn invitation_calendar<C: Connector>(
    engine: &Engine<C>,
    account: &str,
) -> CommandResult<Option<hermod_protocol::AccountCalendar>> {
    Ok(engine.invitation_calendar(&account_id(account)?).await?)
}

pub(crate) async fn set_invitation_calendar<C: Connector>(
    engine: &Engine<C>,
    account: &str,
    calendar: Option<hermod_protocol::AccountCalendar>,
) -> CommandResult<()> {
    let _editing = crate::mail::ACCOUNT_EDIT.lock().await;
    Ok(engine
        .set_invitation_calendar(&account_id(account)?, calendar)
        .await?)
}

pub(crate) async fn pinned_keys<C: Connector>(engine: &Engine<C>) -> CommandResult<Vec<PinnedKey>> {
    Ok(engine.pinned_keys().await?)
}

pub(crate) async fn forget_pinned_key<C: Connector>(
    engine: &Engine<C>,
    scheme: ProtectionScheme,
    address: &str,
) -> CommandResult<()> {
    Ok(engine.forget_pinned_key(scheme, address).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail::{add_account, remove_account, update_account};
    use crate::passwords::SessionPasswords;
    use hermod_engine::fake::{FakeConnector, FakeServer, PLAIN};
    use hermod_engine::{Config, EngineSettings};
    use hermod_protocol::{
        AutocryptMode, CalendarView, Density, MailLayout, SignaturePosition, SortKey,
    };
    use tempfile::TempDir;

    struct Setup {
        directory: TempDir,
        engine: Engine<FakeConnector>,
        passwords: SessionPasswords,
    }

    impl Setup {
        /// With the account `id`. The mock keyring is shared by all tests of this binary, so
        /// a test that deletes a password takes an id no other test uses.
        async fn with_account(id: &str) -> Self {
            crate::passwords::use_mock_keyring();
            let directory = TempDir::new().expect("temp dir");
            let engine = Engine::from_config_file(
                &directory.path().join("data"),
                &directory.path().join("accounts.toml"),
                FakeConnector(FakeServer::new(PLAIN)),
                EngineSettings::default(),
            )
            .expect("engine");
            let passwords = SessionPasswords::new(|_| {});
            let new = NewAccount {
                id: id.to_owned(),
                host: "imap.example.org".to_owned(),
                port: 993,
                starttls: false,
                pop3: None,
                username: "me".to_owned(),
                password: "secret".to_owned(),
                email: "me@example.org".to_owned(),
                display_name: "Me".to_owned(),
                smtp_host: "smtp.example.org".to_owned(),
                smtp_port: 465,
                smtp_starttls: false,
                smtp_username: String::new(),
            };
            add_account(&engine, &passwords, new).await.expect("added");
            Self {
                directory,
                engine,
                passwords,
            }
        }

        fn saved(&self) -> Config {
            Config::load(&self.directory.path().join("accounts.toml")).expect("config")
        }
    }

    #[tokio::test]
    async fn the_edit_form_round_trips_and_remove_deletes_the_account() {
        let setup = Setup::with_account("removed").await;
        let mut form = account_form(&setup.engine, "removed").unwrap();
        assert_eq!(form.password, "");
        assert_eq!(
            (form.host.as_str(), form.port, form.smtp_port),
            ("imap.example.org", 993, 465)
        );
        form.display_name = "Ada".to_owned();
        update_account(&setup.engine, &setup.passwords, form)
            .await
            .unwrap();
        assert_eq!(
            account_form(&setup.engine, "removed").unwrap().display_name,
            "Ada"
        );
        let saved = setup.saved();
        assert_eq!(
            saved.accounts[0].sender.as_ref().unwrap().name.as_deref(),
            Some("Ada")
        );

        remove_account(&setup.engine, &setup.passwords, "removed")
            .await
            .unwrap();
        assert_eq!(setup.saved().accounts.len(), 0);
        assert!(account_form(&setup.engine, "removed").is_err());
    }

    #[tokio::test]
    async fn signatures_are_saved_and_identities_use_them() {
        let setup = Setup::with_account("work").await;
        let saved_signatures = set_signatures(
            &setup.engine,
            vec![Signature {
                id: String::new(),
                name: "Me".to_owned(),
                text: "Me".to_owned(),
            }],
        )
        .await
        .unwrap();
        assert_eq!(signatures(&setup.engine), saved_signatures);
        assert_eq!(setup.saved().signatures, saved_signatures);
        let id = saved_signatures[0].id.clone();
        let identities = vec![
            Identity {
                name: Some("Me".to_owned()),
                email: "me@example.org".to_owned(),
                new_mail_signature: Some(id.clone()),
                reply_signature: None,
                default: false,
            },
            Identity {
                name: None,
                email: "sales@example.org".to_owned(),
                new_mail_signature: None,
                reply_signature: Some(id),
                default: true,
            },
        ];
        set_identities(&setup.engine, "work", identities.clone())
            .await
            .unwrap();
        assert_eq!(setup.saved().identities.len(), 2);
        let listed = &setup.engine.accounts()[0];
        assert_eq!(listed.identities, identities);
        assert_eq!(listed.signatures, saved_signatures);
    }

    /// The splitter's narrow save writes the layout and the list height only: a choice made
    /// elsewhere since the settings were read (HTML for all mail, from the reader) stays.
    #[tokio::test]
    async fn the_mail_layout_is_saved_alone() {
        let setup = Setup::with_account("work").await;
        let general = GeneralSettings {
            density: Density::Compact,
            ..GeneralSettings::default()
        };
        set_general_settings(&setup.engine, general).await.unwrap();
        setup
            .engine
            .set_html_preference(
                "ann@example.org",
                hermod_protocol::HtmlScope::All,
                Some(true),
            )
            .await
            .unwrap();
        let by_subject = MessageSort {
            key: SortKey::Subject,
            descending: false,
        };
        set_mail_layout(
            &setup.engine,
            MailLayout::Columns,
            Some(280),
            Some(300),
            by_subject,
        )
        .await
        .unwrap();
        let read = general_settings(&setup.engine).await.unwrap();
        assert!(read.html_by_default, "the reader's choice was kept");
        assert_eq!(read.density, Density::Compact);
        assert_eq!(read.mail_layout, MailLayout::Columns);
        assert_eq!(read.stacked_list_height, Some(280));
        assert_eq!(read.sidebar_width, Some(300));
        assert_eq!(read.message_sort, by_subject);
        let saved = setup.saved();
        assert_eq!(saved.appearance.message_sort, by_subject);
        assert_eq!(saved.appearance.mail_layout, MailLayout::Columns);
        assert_eq!(saved.appearance.stacked_list_height, Some(280));
        // The General settings, saved from an older copy, leave the layout alone.
        set_general_settings(&setup.engine, general).await.unwrap();
        let read = general_settings(&setup.engine).await.unwrap();
        assert_eq!(read.mail_layout, MailLayout::Columns);
        assert_eq!(read.stacked_list_height, Some(280));
        assert_eq!(read.message_sort, by_subject);
        set_mail_layout(
            &setup.engine,
            MailLayout::Stacked,
            None,
            None,
            MessageSort::default(),
        )
        .await
        .unwrap();
        assert_eq!(setup.saved().appearance.stacked_list_height, None);
        assert_eq!(setup.saved().appearance.sidebar_width, None);
        assert_eq!(
            setup.saved().appearance.message_sort,
            MessageSort::default()
        );
    }

    #[tokio::test]
    async fn settings_and_security_are_saved() {
        let setup = Setup::with_account("work").await;
        let general = GeneralSettings {
            undo_seconds: 0,
            mark_read_seconds: 3,
            density: Density::Compact,
            calendar_view: CalendarView::Month,
            signature_position: SignaturePosition::AboveQuote,
            html_by_default: true,
            reminders: false,
            ..GeneralSettings::default()
        };
        set_general_settings(&setup.engine, general).await.unwrap();
        assert_eq!(general_settings(&setup.engine).await.unwrap(), general);
        let saved = setup.saved();
        assert_eq!(saved.reading.mark_read_seconds, 3);
        assert_eq!(saved.undo.seconds, 0);
        assert!(saved.notifications.enabled && !saved.notifications.reminders);

        let security = AccountSecurity {
            scheme: ProtectionScheme::Smime,
            autocrypt: AutocryptMode::Mutual,
            check_dkim: false,
            ..account_security(&setup.engine, "work").unwrap()
        };
        set_account_security(&setup.engine, "work", security.clone())
            .await
            .unwrap();
        assert_eq!(account_security(&setup.engine, "work").unwrap(), security);
        assert!(setup.saved().accounts[0].smime.preferred);
        setup.engine.shutdown().await;
    }

    #[tokio::test]
    async fn a_security_save_and_an_account_edit_do_not_overwrite_each_other() {
        let setup = Setup::with_account("racing-edits").await;
        let security = AccountSecurity {
            autocrypt: AutocryptMode::Mutual,
            check_dkim: false,
            ..account_security(&setup.engine, "racing-edits").unwrap()
        };
        let mut form = account_form(&setup.engine, "racing-edits").unwrap();
        form.display_name = "Renamed".to_owned();
        let saving = set_account_security(&setup.engine, "racing-edits", security.clone());
        let editing = update_account(&setup.engine, &setup.passwords, form);
        tokio::pin!(saving, editing);
        // Run on one thread, neither would yield between reading the settings and writing
        // them back, so the overwrite cannot be provoked: the test shows they both wait for
        // an edit under way instead.
        let other_edit = crate::mail::ACCOUNT_EDIT.lock().await;
        let wait = std::time::Duration::from_millis(50);
        let saved = tokio::time::timeout(wait, &mut saving).await;
        assert!(saved.is_err(), "the security save ran during another edit");
        let edited = tokio::time::timeout(wait, &mut editing).await;
        assert!(edited.is_err(), "the account edit ran during another edit");
        drop(other_edit);
        let (saved, edited) = tokio::join!(saving, editing);
        saved.unwrap();
        edited.unwrap();
        assert_eq!(
            account_security(&setup.engine, "racing-edits").unwrap(),
            security
        );
        let config = setup.saved();
        assert_eq!(
            config.accounts[0].sender.as_ref().unwrap().name.as_deref(),
            Some("Renamed")
        );
        setup.engine.shutdown().await;
    }
}
