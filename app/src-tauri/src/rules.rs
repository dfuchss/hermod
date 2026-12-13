//! The mail rules: listed and saved by the settings screen, run on a folder from its context
//! menu. Running them on new mail is the engine's own work.

use crate::mail::CommandResult;
use crate::state::AppState;
use hermod_engine::{Connector, Engine, MailboxId};
use hermod_protocol::{MailRule, RuleRun};
use tauri::{AppHandle, State};

pub(crate) async fn list<C: Connector>(engine: &Engine<C>) -> CommandResult<Vec<MailRule>> {
    engine.mail_rules().await.map_err(|error| error.to_string())
}

pub(crate) async fn save<C: Connector>(
    engine: &Engine<C>,
    rules: Vec<MailRule>,
) -> CommandResult<Vec<MailRule>> {
    engine
        .set_mail_rules(rules)
        .await
        .map_err(|error| error.to_string())
}

pub(crate) async fn run<C: Connector>(engine: &Engine<C>, folder: i64) -> CommandResult<RuleRun> {
    engine
        .run_rules(MailboxId(folder))
        .await
        .map_err(|error| error.to_string())
}

/// The mail rules, in the order they run.
#[tauri::command]
pub(crate) async fn list_rules(state: State<'_, AppState>) -> CommandResult<Vec<MailRule>> {
    list(&state.engine).await
}

/// Replaces the mail rules (all of them, in order); returns them as saved.
#[tauri::command]
pub(crate) async fn set_rules(
    state: State<'_, AppState>,
    rules: Vec<MailRule>,
) -> CommandResult<Vec<MailRule>> {
    save(&state.engine, rules).await
}

/// Runs the mail rules on every message in a folder, as one action.
#[tauri::command]
pub(crate) async fn run_rules(
    app: AppHandle,
    state: State<'_, AppState>,
    folder: i64,
) -> CommandResult<RuleRun> {
    let result = run(&state.engine, folder).await;
    crate::badge::refresh_later(&app);
    crate::message_window::refresh_later(&app);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_engine::fake::{FakeConnector, FakeServer, PLAIN};
    use hermod_engine::{
        AccountConfig, AccountId, Config, ConnectionSecurity, EngineSettings, ImapServer, Incoming,
        RuleAction, RuleCondition, TextCondition, TextTest,
    };
    use tempfile::TempDir;

    #[tokio::test]
    async fn rules_are_saved_listed_and_run_on_a_folder() {
        let directory = TempDir::new().unwrap();
        let server = FakeServer::new(PLAIN);
        server.add_mailbox("Lists");
        server.deliver(
            "INBOX",
            b"From: list@lists.example.org\r\nSubject: digest\r\n\r\nhi\r\n",
        );
        let config_file = directory.path().join("accounts.toml");
        Config {
            accounts: vec![AccountConfig {
                id: AccountId::new("work").unwrap(),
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
            }],
            ..Config::default()
        }
        .save(&config_file)
        .unwrap();
        let engine = Engine::from_config_file(
            &directory.path().join("data"),
            &config_file,
            FakeConnector(server),
            EngineSettings::default(),
        )
        .unwrap();
        let account = AccountId::new("work").unwrap();
        engine.sync(&account).await.unwrap();
        let lists = engine.mailbox_named(&account, "Lists").await.unwrap();
        let rule = MailRule {
            name: "Lists".to_owned(),
            enabled: true,
            accounts: Some(vec!["work".to_owned()]),
            conditions: vec![RuleCondition::From(TextCondition {
                test: TextTest::Contains,
                value: "lists.example.org".to_owned(),
            })],
            actions: vec![RuleAction::Move { folder: lists.0 }],
            ..MailRule::default()
        };
        let saved = save(&engine, vec![rule]).await.unwrap();
        assert_eq!(list(&engine).await.unwrap(), saved);
        assert_eq!(Config::load(&config_file).unwrap().rules, saved);

        let inbox = engine.mailbox_named(&account, "INBOX").await.unwrap();
        let run = run(&engine, inbox.0).await.unwrap();
        assert_eq!((run.checked, run.matched), (1, 1));
        assert_eq!(engine.messages(lists, 0, 10).await.unwrap().len(), 1);
        assert!(save(&engine, vec![MailRule::default()]).await.is_err());
    }
}
