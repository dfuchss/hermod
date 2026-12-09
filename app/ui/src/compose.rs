//! The compose window: sending account, recipients, subject, the Markdown text, an optional
//! HTML alternative and attachments (read in the page from a file input, so no file system
//! permission is needed).

use crate::api;
use crate::dialog::Modal;
use crate::format;
use crate::state::Ui;
use hermod_protocol::{ComposeDraft, DraftAttachment};
use leptos::html;
use leptos::prelude::*;
use leptos_icons::Icon;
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
    let thread = StoredValue::new((
        draft.in_reply_to.clone(),
        draft.references.clone(),
        draft.original,
        draft.replaces_failed,
    ));
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let (in_reply_to, references, original, replaces_failed) = thread.get_value();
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
            original,
            replaces_failed,
        };
        busy.set(true);
        leptos::task::spawn_local(async move {
            match api::send_message(&outgoing).await {
                Ok(()) => {
                    ui.compose.set(None);
                    // The refused mail this was an edit of is gone now.
                    if replaces_failed.is_some() {
                        ui.load_failed_mail().await;
                    }
                }
                Err(message) => error.set(Some(message)),
            }
            busy.set(false);
        });
    };
    let monospace = RwSignal::new(false);
    let title = if draft.subject.is_empty() {
        "New message".to_owned()
    } else {
        draft.subject.clone()
    };
    view! {
        <form class="compose" on:submit=submit>
            <div class="compose-titlebar">
                <h3 class="ellipsis">{title}</h3>
                <button
                    type="button"
                    class="icon-button"
                    aria-label="Discard"
                    data-tooltip="Discard"
                    on:click=move |_| ui.compose.set(None)
                >
                    <Icon icon=icondata::LuX />
                </button>
            </div>
            <label class="compose-field">
                <span>"From"</span>
                <select on:change=move |event| account.set(event_target_value(&event))>
                    <SendingAccounts selected=draft.account.clone() />
                </select>
            </label>
            <div class="compose-field">
                <label for="compose-to"><span>"To"</span></label>
                <input
                    id="compose-to"
                    required
                    autofocus
                    placeholder="Ann <ann@example.org>, bob@example.org"
                    bind:value=to
                />
                <Show when=move || !show_copies.get()>
                    <button type="button" class="ghost cc-toggle" on:click=move |_| show_copies.set(true)>
                        "Cc / Bcc"
                    </button>
                </Show>
            </div>
            <Show when=move || show_copies.get()>
                <label class="compose-field"><span>"Cc"</span><input bind:value=cc /></label>
                <label class="compose-field"><span>"Bcc"</span><input bind:value=bcc /></label>
            </Show>
            <label class="compose-field">
                <span>"Subject"</span>
                <input class="compose-subject" bind:value=subject />
            </label>
            <label class="visually-hidden" for="compose-text">"Message (Markdown)"</label>
            <textarea
                id="compose-text"
                class="compose-text"
                class:monospace=monospace
                placeholder="Write your message… Markdown works: **bold**, _italic_, lists and links."
                bind:value=body
            ></textarea>
            <AttachmentList attachments />
            {move || {
                error
                    .get()
                    .map(|message| {
                        view! {
                            <p class="form-error" role="alert">
                                <Icon icon=icondata::LuCircleAlert />
                                {message}
                            </p>
                        }
                    })
            }}
            <div class="compose-footer">
                <AttachButton attachments error />
                <button
                    type="button"
                    class="icon-button"
                    aria-label="Monospace editor"
                    data-tooltip="Monospace editor"
                    aria-pressed=move || monospace.get().to_string()
                    on:click=move |_| monospace.update(|on| *on = !*on)
                >
                    <Icon icon=icondata::LuType />
                </button>
                <label class="compose-option">
                    <input type="checkbox" bind:checked=html_alternative />
                    "Also send as HTML"
                </label>
                <span class="spacer"></span>
                <span class="markdown-hint">"Markdown"</span>
                <button type="submit" class="primary" disabled=busy>
                    <Icon icon=icondata::LuSend />
                    {move || if busy.get() { "Sending…" } else { "Send" }}
                </button>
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

/// The paperclip button with its hidden file input.
#[component]
fn AttachButton(
    attachments: RwSignal<Vec<DraftAttachment>>,
    error: RwSignal<Option<String>>,
) -> impl IntoView {
    let file_input = NodeRef::<html::Input>::new();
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
        <button
            type="button"
            class="icon-button"
            aria-label="Attach files"
            data-tooltip="Attach files"
            on:click=move |_| {
                if let Some(input) = file_input.get_untracked() {
                    input.click();
                }
            }
        >
            <Icon icon=icondata::LuPaperclip />
        </button>
        <input class="file-input" type="file" multiple node_ref=file_input on:change=on_files />
    }
}

/// The attached files as chips, each with a button to remove it.
#[component]
fn AttachmentList(attachments: RwSignal<Vec<DraftAttachment>>) -> impl IntoView {
    view! {
        <ul class="compose-attachments">
            {move || {
                attachments
                    .get()
                    .into_iter()
                    .enumerate()
                    .map(|(index, attachment)| {
                        let size = format::size(attachment.data.len());
                        view! {
                            <li class="attachment-chip">
                                <span class="file-icon"><Icon icon=icondata::LuPaperclip /></span>
                                <span class="file-text">
                                    <span class="file-name ellipsis">{attachment.filename}</span>
                                    <span class="file-size">{size}</span>
                                </span>
                                <button
                                    type="button"
                                    class="icon-button"
                                    aria-label="Remove attachment"
                                    on:click=move |_| attachments.update(|attached| {
                                        attached.remove(index);
                                    })
                                >
                                    <Icon icon=icondata::LuX />
                                </button>
                            </li>
                        }
                    })
                    .collect_view()
            }}
        </ul>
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
