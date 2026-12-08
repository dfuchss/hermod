//! The compose window: sending account, recipients, subject, the Markdown text, an optional
//! HTML alternative and attachments (read in the page from a file input, so no file system
//! permission is needed).

use crate::api;
use crate::dialog::Modal;
use crate::state::Ui;
use hermod_protocol::{ComposeDraft, DraftAttachment};
use leptos::prelude::*;
use wasm_bindgen_futures::JsFuture;

#[component]
pub(crate) fn ComposeWindow() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let open = Signal::derive(move || ui.compose.with(Option::is_some));
    view! {
        <Modal open on_close=move || ui.compose.set(None) class="compose-dialog">
            {move || ui.compose.get().map(|draft| view! { <ComposeForm draft/> })}
        </Modal>
    }
}

#[component]
fn ComposeForm(draft: ComposeDraft) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let account = RwSignal::new(draft.account.clone());
    let to = RwSignal::new(draft.to.clone());
    let cc = RwSignal::new(draft.cc.clone());
    let bcc = RwSignal::new(draft.bcc.clone());
    let show_copies = RwSignal::new(!draft.cc.is_empty() || !draft.bcc.is_empty());
    let subject = RwSignal::new(draft.subject.clone());
    let body = RwSignal::new(draft.body_markdown.clone());
    let html_alternative = RwSignal::new(draft.html_alternative);
    let attachments = RwSignal::new(draft.attachments.clone());
    let thread = StoredValue::new((draft.in_reply_to.clone(), draft.references.clone()));
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let (in_reply_to, references) = thread.get_value();
        let outgoing = ComposeDraft {
            account: account.get_untracked(),
            to: to.get_untracked(),
            cc: cc.get_untracked(),
            bcc: bcc.get_untracked(),
            subject: subject.get_untracked(),
            body_markdown: body.get_untracked(),
            html_alternative: html_alternative.get_untracked(),
            in_reply_to,
            references,
            attachments: attachments.get_untracked(),
        };
        busy.set(true);
        leptos::task::spawn_local(async move {
            match api::send_message(&outgoing).await {
                Ok(()) => ui.compose.set(None),
                Err(message) => error.set(Some(message)),
            }
            busy.set(false);
        });
    };
    view! {
        <form class="dialog-body form compose" on:submit=submit>
            <h3>{if draft.subject.is_empty() { "New message".to_owned() } else { draft.subject.clone() }}</h3>
            <label class="compose-field">
                "From"
                <select on:change=move |event| account.set(event_target_value(&event))>
                    <SendingAccounts selected=draft.account.clone()/>
                </select>
            </label>
            <label class="compose-field">
                "To"
                <input required autofocus placeholder="Ann <ann@example.org>, bob@example.org" bind:value=to/>
            </label>
            <Show
                when=move || show_copies.get()
                fallback=move || {
                    view! {
                        <button type="button" class="link-button" on:click=move |_| show_copies.set(true)>
                            "Cc / Bcc"
                        </button>
                    }
                }
            >
                <label class="compose-field">"Cc" <input bind:value=cc/></label>
                <label class="compose-field">"Bcc" <input bind:value=bcc/></label>
            </Show>
            <label class="compose-field">"Subject" <input bind:value=subject/></label>
            <label class="compose-field compose-body">
                "Message (Markdown)"
                <textarea class="compose-text" bind:value=body></textarea>
            </label>
            <label class="compose-option">
                <input type="checkbox" bind:checked=html_alternative/>
                "Also send as HTML"
            </label>
            <AttachmentPicker attachments error/>
            {move || error.get().map(|message| view! { <p class="error">{message}</p> })}
            <div class="dialog-actions">
                <button type="button" on:click=move |_| ui.compose.set(None)>"Discard"</button>
                <button type="submit" class="primary" disabled=busy>"Send"</button>
            </div>
        </form>
    }
}

/// The accounts that can send, as options; `selected` is preselected.
#[component]
fn SendingAccounts(selected: String) -> impl IntoView {
    let ui = expect_context::<Ui>();
    ui.accounts
        .get_untracked()
        .into_iter()
        .filter_map(|account| {
            let sender = account.sender?;
            let is_selected = account.id == selected;
            Some(view! {
                <option value=account.id.clone() selected=is_selected>
                    {format!("{} ({sender})", account.id)}
                </option>
            })
        })
        .collect_view()
}

#[component]
fn AttachmentPicker(
    attachments: RwSignal<Vec<DraftAttachment>>,
    error: RwSignal<Option<String>>,
) -> impl IntoView {
    let on_files = move |event: leptos::ev::Event| {
        let input: web_sys::HtmlInputElement = event_target(&event);
        leptos::task::spawn_local(async move {
            match read_files(&input).await {
                Ok(files) => attachments.update(|attached| attached.extend(files)),
                Err(message) => error.set(Some(message)),
            }
            // The same file can be picked again.
            input.set_value("");
        });
    };
    view! {
        <div class="attachment-picker">
            <label class="compose-option">
                "Attach files"
                <input type="file" multiple on:change=on_files/>
            </label>
            <ul class="attachment-list">
                {move || {
                    attachments
                        .get()
                        .into_iter()
                        .enumerate()
                        .map(|(index, attachment)| {
                            view! {
                                <li class="attachment-item">
                                    <span class="name">{attachment.filename}</span>
                                    <button
                                        type="button"
                                        class="ghost"
                                        aria-label="Remove attachment"
                                        on:click=move |_| attachments.update(|attached| {
                                            attached.remove(index);
                                        })
                                    >
                                        "×"
                                    </button>
                                </li>
                            }
                        })
                        .collect_view()
                }}
            </ul>
        </div>
    }
}

/// The picked files with their contents.
async fn read_files(input: &web_sys::HtmlInputElement) -> Result<Vec<DraftAttachment>, String> {
    let Some(files) = input.files() else {
        return Ok(Vec::new());
    };
    let mut attachments = Vec::new();
    for index in 0..files.length() {
        let Some(file) = files.get(index) else {
            continue;
        };
        let buffer = JsFuture::from(file.array_buffer())
            .await
            .map_err(|failure| format!("reading {} failed: {failure:?}", file.name()))?;
        let mime_type = file.type_();
        attachments.push(DraftAttachment {
            filename: file.name(),
            mime_type: if mime_type.is_empty() {
                "application/octet-stream".to_owned()
            } else {
                mime_type
            },
            data: js_sys::Uint8Array::new(&buffer).to_vec(),
        });
    }
    Ok(attachments)
}
