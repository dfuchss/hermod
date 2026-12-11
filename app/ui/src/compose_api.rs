//! Typed wrappers of the commands around compose windows and drafts (see the backend's
//! `compose.rs`). A compose window may call only those its capability grants.

use crate::tauri::call;
use hermod_protocol::{ComposeDraft, ComposeOpen, DraftSaved, DraftSummary};
use serde::Serialize;
use wasm_bindgen::JsValue;

#[derive(Serialize)]
struct OpenArguments<'a> {
    open: &'a ComposeOpen,
}

/// Opens a compose window (or brings forward the one that has the draft already).
pub(crate) async fn open_compose(open: &ComposeOpen) -> Result<(), String> {
    call("open_compose", OpenArguments { open }).await
}

/// What this compose window opens with; `close` is a channel ([`crate::tauri::channel`])
/// through which the backend asks the page to save and close the window.
pub(crate) async fn compose_start(close: &JsValue) -> Result<ComposeDraft, String> {
    crate::tauri::call_with_channel("compose_start", "close", close).await
}

#[derive(Serialize)]
struct DraftArguments<'a> {
    draft: &'a ComposeDraft,
}

/// Saves this window's draft (sealed if it will be encrypted).
pub(crate) async fn save_draft(draft: &ComposeDraft) -> Result<DraftSaved, String> {
    call("save_draft", DraftArguments { draft }).await
}

/// Sends this window's message; returns the action for `undo_send`.
pub(crate) async fn send_compose(draft: &ComposeDraft) -> Result<i64, String> {
    call("send_compose", DraftArguments { draft }).await
}

#[derive(Serialize)]
struct IdArgument {
    id: i64,
}

/// Deletes a saved draft here and on the server.
pub(crate) async fn discard_draft(id: i64) -> Result<(), String> {
    call("discard_draft", IdArgument { id }).await
}

#[derive(Serialize)]
struct AccountArgument<'a> {
    account: &'a str,
}

/// The Drafts mailbox of the account.
pub(crate) async fn list_drafts(account: &str) -> Result<Vec<DraftSummary>, String> {
    call("list_drafts", AccountArgument { account }).await
}

#[derive(Serialize)]
struct TitleArgument<'a> {
    title: &'a str,
}

/// Shows `title` as this window's title.
pub(crate) async fn compose_title(title: &str) -> Result<(), String> {
    call("compose_title", TitleArgument { title }).await
}

#[derive(Serialize)]
struct CloseArgument {
    close: bool,
}

/// Closes this window (`close`), or keeps it open after a close was asked for.
pub(crate) async fn close_compose(close: bool) -> Result<(), String> {
    call("close_compose", CloseArgument { close }).await
}
