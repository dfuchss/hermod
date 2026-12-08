//! What the commands do, generic over the engine's connector so tests can run it against the
//! fake server. Errors become plain messages for the UI.

use crate::passwords::SessionPasswords;
use hermod_engine::{
    AccountConfig, AccountId, Config, ConnectionSecurity, Connector, Engine, ImapServer, MessageId,
    Sender, SmtpServer, secrets,
};
use hermod_protocol::{AddedAccount, DisplayMessage, MailboxSummary, MessageSummary, NewAccount};
use std::path::Path;

pub(crate) type CommandResult<T> = Result<T, String>;

pub(crate) fn account_id(id: &str) -> CommandResult<AccountId> {
    AccountId::new(id).map_err(|error| error.to_string())
}

pub(crate) async fn mailboxes<C: Connector>(
    engine: &Engine<C>,
    account: &str,
) -> CommandResult<Vec<MailboxSummary>> {
    engine
        .mailboxes(&account_id(account)?)
        .await
        .map_err(|error| error.to_string())
}

/// Where a page of a message list starts and how long it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Page {
    pub offset: usize,
    pub limit: usize,
}

pub(crate) async fn messages<C: Connector>(
    engine: &Engine<C>,
    account: &str,
    mailbox: &str,
    page: Page,
) -> CommandResult<Vec<MessageSummary>> {
    engine
        .messages(&account_id(account)?, mailbox, page.offset, page.limit)
        .await
        .map_err(|error| error.to_string())
}

/// A page of the search hits. The engine has no offset for searches, so this asks for every hit
/// up to the end of the page and skips the ones before it.
pub(crate) async fn search<C: Connector>(
    engine: &Engine<C>,
    query: &str,
    page: Page,
) -> CommandResult<Vec<MessageSummary>> {
    let hits = engine
        .search(query, page.offset.saturating_add(page.limit))
        .await
        .map_err(|error| error.to_string())?;
    Ok(hits.into_iter().skip(page.offset).collect())
}

pub(crate) async fn message<C: Connector>(
    engine: &Engine<C>,
    id: i64,
) -> CommandResult<DisplayMessage> {
    engine
        .message(MessageId(id))
        .await
        .map_err(|error| error.to_string())
}

/// Saves the account to the accounts file and its password to the keyring (or, without one,
/// for this session), and adds it to the running engine.
pub(crate) async fn add_account<C: Connector>(
    engine: &Engine<C>,
    config_file: &Path,
    passwords: &SessionPasswords,
    new: NewAccount,
) -> CommandResult<AddedAccount> {
    let account = account_config(&new)?;
    let mut config = Config::load(config_file).map_err(|error| error.to_string())?;
    config
        .add_account(account.clone())
        .map_err(|error| error.to_string())?;
    engine
        .add_account(account.clone())
        .await
        .map_err(|error| error.to_string())?;
    config
        .save(config_file)
        .map_err(|error| error.to_string())?;
    let keyring_error = secrets::save_password(&account.id, &new.password)
        .err()
        .map(|error| error.to_string());
    passwords.remember(account.id.clone(), new.password);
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
        return Err("server and user name are required".to_owned());
    }
    Ok(AccountConfig {
        id: account_id(new.id.trim())?,
        imap: ImapServer {
            host: host.to_owned(),
            port: new.port,
            security: security(new.starttls),
            username: username.to_owned(),
        },
        smtp: non_empty(&new.smtp_host).map(|smtp_host| SmtpServer {
            host: smtp_host,
            port: new.smtp_port,
            security: security(new.smtp_starttls),
            username: username.to_owned(),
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
    use hermod_engine::EngineSettings;
    use hermod_engine::fake::{FakeConnector, FakeServer, PLAIN};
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
            let engine = Engine::open(
                &directory.path().join("data"),
                Vec::new(),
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
            add_account(&self.engine, &self.config_file(), &self.passwords, new).await
        }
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
            saved.accounts[0].imap.security,
            ConnectionSecurity::StartTls
        );
        let work = account_id("work").unwrap();
        assert_eq!(
            secrets::load_password(&work).unwrap().as_deref(),
            Some("secret")
        );
        assert!(setup.add(new_account()).await.is_err());

        setup.engine.sync(&work).await.unwrap();
        let inbox = mailboxes(&setup.engine, "work").await.unwrap();
        assert_eq!(inbox[0].message_count, 3);
        let page = Page {
            offset: 1,
            limit: 5,
        };
        let listed = messages(&setup.engine, "work", "INBOX", page)
            .await
            .unwrap();
        assert_eq!(listed.len(), 2);
        let shown = message(&setup.engine, listed[0].id).await.unwrap();
        assert!(shown.body_text.contains("about"), "{}", shown.body_text);
        setup.engine.shutdown().await;
    }

    #[tokio::test]
    async fn search_pages_skip_earlier_hits() {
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

        let all = Page {
            offset: 0,
            limit: 10,
        };
        let hits = search(&setup.engine, "about", all).await.unwrap();
        assert_eq!(hits.len(), 3);
        let second = Page {
            offset: 1,
            limit: 1,
        };
        let page = search(&setup.engine, "about", second).await.unwrap();
        assert_eq!(page, hits[1..2]);
        setup.engine.shutdown().await;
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
