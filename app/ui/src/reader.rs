//! The reader: actions (reply, flags, move, delete), headers, attachments and the body, as text
//! with clickable links or as sanitised HTML in a sandboxed iframe.

use crate::api;
use crate::format;
use crate::links::{self, Segment};
use crate::state::Ui;
use hermod_protocol::{AttachmentSummary, ComposeDraft, DisplayMessage, ReplyKind};
use leptos::prelude::*;

const SEEN: &str = "\\Seen";
const FLAGGED: &str = "\\Flagged";

#[component]
pub(crate) fn Reader() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let message = LocalResource::new(move || {
        let id = ui.message.get();
        async move {
            match id {
                Some(id) => api::get_message(id).await.map(Some),
                None => Ok(None),
            }
        }
    });
    view! {
        <section class="reader">
            <Transition fallback=|| view! { <p class="muted">"Loading…"</p> }>
                {move || {
                    message
                        .get()
                        .map(|loaded| match loaded {
                            Ok(Some(message)) => view! { <Message message/> }.into_any(),
                            Ok(None) => {
                                view! { <p class="empty muted">"No message selected."</p> }
                                    .into_any()
                            }
                            Err(error) => view! { <p class="error">{error}</p> }.into_any(),
                        })
                }}
            </Transition>
        </section>
    }
}

fn header_line(label: &'static str, value: Option<String>) -> impl IntoView {
    value.map(|value| {
        view! {
            <dt>{label}</dt>
            <dd>{value}</dd>
        }
    })
}

/// The open message's identity and flags, shared by its actions.
#[derive(Clone, Copy)]
struct OpenMessage {
    id: i64,
    account: StoredValue<String>,
    mailbox: StoredValue<String>,
    flags: RwSignal<Vec<String>>,
}

impl OpenMessage {
    fn has(self, flag: &str) -> bool {
        self.flags
            .with(|flags| flags.iter().any(|known| known == flag))
    }

    /// Sets or clears a flag; the reader and the list follow once the store has it.
    fn set_flag(self, ui: Ui, flag: &'static str, set: bool) {
        leptos::task::spawn_local(async move {
            if ui.report(api::set_flag(self.id, flag, set).await).is_some() {
                self.flags.update(|flags| {
                    flags.retain(|known| known != flag);
                    if set {
                        flags.push(flag.to_owned());
                    }
                });
                ui.changed_locally(self.account.get_value());
            }
        });
    }
}

#[component]
fn Message(message: DisplayMessage) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let open = OpenMessage {
        id: message.id,
        account: StoredValue::new(message.account.clone()),
        mailbox: StoredValue::new(message.mailbox.clone()),
        flags: RwSignal::new(message.flags.clone()),
    };
    // Opening a message reads it.
    if !open.has(SEEN) {
        open.set_flag(ui, SEEN, true);
    }
    let date = message
        .date
        .map(|date| format::full_date(date, format::local_offset_seconds(date)));
    view! {
        <article class="message">
            <MessageActions open/>
            <h2 class="message-subject">
                {message.subject.unwrap_or_else(|| "(no subject)".to_owned())}
            </h2>
            <dl class="headers">
                {header_line("From", message.from)}
                {header_line("To", message.to)}
                {header_line("Cc", message.cc)}
                {header_line("Date", date)}
            </dl>
            {message
                .encrypted
                .then(|| {
                    view! {
                        <p class="encrypted">
                            "This message is encrypted. Hermod cannot decrypt it yet."
                        </p>
                    }
                })}
            <Attachments attachments=message.attachments/>
            <MessageBody text=message.body_text html=message.sanitized_html/>
        </article>
    }
}

#[component]
fn MessageActions(open: OpenMessage) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let reply = move |kind: ReplyKind| {
        leptos::task::spawn_local(async move {
            if let Some(draft) = ui.report(api::reply_draft(open.id, kind).await) {
                ui.compose.set(Some(draft));
            }
        });
    };
    let leave = move |result: Result<(), String>| {
        if ui.report(result).is_some() {
            ui.message.set(None);
            ui.changed_locally(open.account.get_value());
        }
    };
    let delete = move |_| {
        leptos::task::spawn_local(async move { leave(api::delete_message(open.id).await) });
    };
    let move_to = move |event: leptos::ev::Event| {
        let destination = event_target_value(&event);
        if !destination.is_empty() {
            leptos::task::spawn_local(async move {
                leave(api::move_message(open.id, &destination).await);
            });
        }
    };
    let toggle = move |flag: &'static str| open.set_flag(ui, flag, !open.has(flag));
    view! {
        <div class="message-actions" role="toolbar" aria-label="Message actions">
            <div class="action-group">
                <button class="action" on:click=move |_| reply(ReplyKind::Reply)>"Reply"</button>
                <button class="action" on:click=move |_| reply(ReplyKind::ReplyAll)>
                    "Reply all"
                </button>
                <button class="action" on:click=move |_| reply(ReplyKind::Forward)>"Forward"</button>
            </div>
            <div class="action-group">
                <button class="action" aria-pressed=move || (!open.has(SEEN)).to_string() on:click=move |_| toggle(SEEN)>
                    {move || if open.has(SEEN) { "Mark unread" } else { "Mark read" }}
                </button>
                <button class="action" aria-pressed=move || open.has(FLAGGED).to_string() on:click=move |_| toggle(FLAGGED)>
                    {move || if open.has(FLAGGED) { "Unflag" } else { "Flag" }}
                </button>
            </div>
            <div class="action-group">
                <select class="action move-target" aria-label="Move to mailbox" on:change=move_to>
                    <option value="" selected>"Move to…"</option>
                    <MoveTargets open/>
                </select>
                <button class="action danger" on:click=delete>"Delete"</button>
            </div>
        </div>
    }
}

/// The other mailboxes of the message's account, as options of the move select.
#[component]
fn MoveTargets(open: OpenMessage) -> impl IntoView {
    let ui = expect_context::<Ui>();
    move || {
        let current = open.mailbox.get_value();
        ui.mailboxes.with(|all| {
            all.get(&open.account.get_value())
                .into_iter()
                .flatten()
                .filter(|mailbox| mailbox.name != current)
                .map(|mailbox| {
                    let name = mailbox.name.clone();
                    let label = mailbox.display_name.clone();
                    view! { <option value=name>{label}</option> }
                })
                .collect_view()
        })
    }
}

/// The body as text (default) or, if the message has HTML, as sanitised HTML in an iframe
/// without scripts and with a unique origin (`sandbox` without any allowance).
#[component]
fn MessageBody(text: String, html: Option<String>) -> impl IntoView {
    let show_html = RwSignal::new(false);
    let has_html = html.is_some();
    let html = StoredValue::new(html.unwrap_or_default());
    let text = StoredValue::new(text);
    view! {
        {has_html
            .then(|| {
                view! {
                    <div class="body-view" role="group" aria-label="Show the message as">
                        <button
                            class="body-view-option"
                            aria-pressed=move || (!show_html.get()).to_string()
                            on:click=move |_| show_html.set(false)
                        >
                            "Text"
                        </button>
                        <button
                            class="body-view-option"
                            aria-pressed=move || show_html.get().to_string()
                            on:click=move |_| show_html.set(true)
                        >
                            "HTML"
                        </button>
                    </div>
                }
            })}
        {move || {
            if show_html.get() {
                view! {
                    <iframe
                        class="html-body"
                        title="Message as HTML"
                        sandbox=""
                        srcdoc=html.get_value()
                    ></iframe>
                }
                    .into_any()
            } else {
                view! { <LinkedText text=text.get_value()/> }.into_any()
            }
        }}
    }
}

/// Plain text with its web and mail links clickable: web links open in the browser after a
/// native confirmation, mail links open the compose window.
#[component]
fn LinkedText(text: String) -> impl IntoView {
    let parts = links::segments(&text)
        .into_iter()
        .map(|segment| match segment {
            Segment::Text(text) => text.into_any(),
            Segment::Web(url) => view! { <TextLink url mail=false/> }.into_any(),
            Segment::Mail(url) => view! { <TextLink url mail=true/> }.into_any(),
        })
        .collect_view();
    view! { <pre class="body">{parts}</pre> }
}

/// A link without `href`, so the webview itself never navigates anywhere.
#[component]
fn TextLink(url: String, mail: bool) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let target = StoredValue::new(url.clone());
    let follow = move || {
        let url = target.get_value();
        if mail {
            compose_to(ui, links::mail_address(&url));
        } else {
            leptos::task::spawn_local(async move {
                ui.report(api::open_url(&url).await);
            });
        }
    };
    view! {
        <a
            class="link"
            role="link"
            tabindex="0"
            title=target.get_value()
            on:click=move |_| follow()
            on:keydown=move |event| {
                if event.key() == "Enter" {
                    follow();
                }
            }
        >
            {url}
        </a>
    }
}

fn compose_to(ui: Ui, address: &str) {
    ui.compose_new();
    ui.compose.update(|draft| {
        if let Some(draft) = draft {
            *draft = ComposeDraft {
                to: address.to_owned(),
                ..draft.clone()
            };
        }
    });
}

#[component]
fn Attachments(attachments: Vec<AttachmentSummary>) -> impl IntoView {
    (!attachments.is_empty()).then(|| {
        view! {
            <ul class="attachments">
                {attachments
                    .into_iter()
                    .map(|attachment| {
                        let name = attachment
                            .filename
                            .unwrap_or_else(|| "(unnamed)".to_owned());
                        view! {
                            <li>
                                <span class="name">{name}</span>
                                <span class="muted">
                                    {format!(
                                        " {} · {}",
                                        attachment.mime_type,
                                        format::size(attachment.size),
                                    )}
                                </span>
                            </li>
                        }
                    })
                    .collect_view()}
            </ul>
        }
    })
}
