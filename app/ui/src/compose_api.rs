//! Typed wrappers of the commands around compose windows and drafts (see the backend's
//! `compose.rs`). A compose window may call only those its capability grants.

use hermod_protocol::{ComposeDraft, ComposeOpen, DraftSaved, DraftSummary};
use wasm_bindgen::JsValue;

crate::tauri::commands! {
    /// Opens a compose window (or brings forward the one that has the draft already).
    pub(crate) fn open_compose(open: &ComposeOpen) -> ();

    /// Saves this window's draft (sealed if it will be encrypted).
    pub(crate) fn save_draft(draft: &ComposeDraft) -> DraftSaved;

    /// Sends this window's message; returns the action for `undo_send`.
    pub(crate) fn send_compose(draft: &ComposeDraft) -> i64;

    /// Deletes a saved draft here and on the server.
    pub(crate) fn discard_draft(id: i64) -> ();

    /// The Drafts mailbox of the account.
    pub(crate) fn list_drafts(account: &str) -> Vec<DraftSummary>;

    /// Shows `title` as this window's title.
    pub(crate) fn compose_title(title: &str) -> ();

    /// Closes this window (`close`), or keeps it open after a close was asked for.
    pub(crate) fn close_compose(close: bool) -> ();
}

/// What this compose window opens with; `close` is a channel ([`crate::tauri::channel`])
/// through which the backend asks the page to save and close the window.
pub(crate) async fn compose_start(close: &JsValue) -> Result<ComposeDraft, String> {
    crate::tauri::call_with_channel("compose_start", "close", close).await
}
