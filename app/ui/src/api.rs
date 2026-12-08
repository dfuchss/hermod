//! Typed wrappers of the backend commands.

use crate::tauri::call;
use hermod_protocol::{
    AccountSummary, AddedAccount, AppInfo, DisplayMessage, MailboxSummary, MessageSummary,
    NewAccount,
};
use serde::Serialize;

pub(crate) async fn app_info() -> Result<AppInfo, String> {
    call("app_info", ()).await
}

pub(crate) async fn list_accounts() -> Result<Vec<AccountSummary>, String> {
    call("list_accounts", ()).await
}

#[derive(Serialize)]
struct AddAccountArguments<'a> {
    account: &'a NewAccount,
}

pub(crate) async fn add_account(account: &NewAccount) -> Result<AddedAccount, String> {
    call("add_account", AddAccountArguments { account }).await
}

#[derive(Serialize)]
struct AccountArgument<'a> {
    account: &'a str,
}

pub(crate) async fn list_mailboxes(account: &str) -> Result<Vec<MailboxSummary>, String> {
    call("list_mailboxes", AccountArgument { account }).await
}

#[derive(Serialize)]
struct ListMessagesArguments<'a> {
    account: &'a str,
    mailbox: &'a str,
    offset: usize,
    limit: usize,
}

/// A page of a mailbox (by its server name), newest first.
pub(crate) async fn list_messages(
    account: &str,
    mailbox: &str,
    offset: usize,
    limit: usize,
) -> Result<Vec<MessageSummary>, String> {
    let arguments = ListMessagesArguments {
        account,
        mailbox,
        offset,
        limit,
    };
    call("list_messages", arguments).await
}

#[derive(Serialize)]
struct SearchArguments<'a> {
    query: &'a str,
    offset: usize,
    limit: usize,
}

pub(crate) async fn search(
    query: &str,
    offset: usize,
    limit: usize,
) -> Result<Vec<MessageSummary>, String> {
    call(
        "search",
        SearchArguments {
            query,
            offset,
            limit,
        },
    )
    .await
}

#[derive(Serialize)]
struct MessageArgument {
    id: i64,
}

pub(crate) async fn get_message(id: i64) -> Result<DisplayMessage, String> {
    call("get_message", MessageArgument { id }).await
}

pub(crate) async fn sync_now() -> Result<(), String> {
    call("sync_now", ()).await
}

pub(crate) async fn password_requests() -> Result<Vec<String>, String> {
    call("password_requests", ()).await
}

#[derive(Serialize)]
struct PasswordArguments<'a> {
    account: &'a str,
    password: &'a str,
}

pub(crate) async fn provide_password(account: &str, password: &str) -> Result<(), String> {
    call("provide_password", PasswordArguments { account, password }).await
}
