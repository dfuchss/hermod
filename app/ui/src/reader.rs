//! The reader: actions (reply, flags, move, delete), headers, attachments and the body, as text
//! with clickable links or as sanitised HTML in a sandboxed iframe.

use crate::api;
use crate::authentication::DomainStatus;
use crate::dialog::Modal;
use crate::format;
use crate::links::{self, Segment};
use crate::security::SecurityStatus;
use crate::sidebar::{LOGO, mailbox_icon};
use crate::state::Ui;
use crate::tree::mailbox_tree;
use hermod_protocol::{AttachmentSummary, ComposeDraft, DisplayMessage, ReplyKind};
use leptos::prelude::*;
use leptos_icons::Icon;

const SEEN: &str = "\\Seen";
const FLAGGED: &str = "\\Flagged";

/// Decrypting the open message when the user asks for it. Selecting a message never makes gpg
/// ask for a passphrase; the Decrypt button of a locked message does.
#[derive(Clone, Copy)]
pub(crate) struct Decryption {
    /// The open message, decrypted on request (in memory only, dropped with the selection).
    shown: RwSignal<Option<DisplayMessage>>,
    /// gpg is at work, perhaps waiting for the passphrase.
    pub busy: RwSignal<bool>,
}

impl Decryption {
    pub(crate) fn request(self, ui: Ui, id: i64) {
        self.busy.set(true);
        leptos::task::spawn_local(async move {
            let decrypted = ui.report(api::decrypt_message(id).await);
            self.busy.set(false);
            // The answer may come long after the user moved on to another message.
            if ui.message.get_untracked() == Some(id) {
                self.shown.set(decrypted);
            }
        });
    }
}

#[component]
pub(crate) fn Reader() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let decryption = Decryption {
        shown: RwSignal::new(None),
        busy: RwSignal::new(false),
    };
    provide_context(decryption);
    let message = LocalResource::new(move || {
        let id = ui.message.get();
        async move {
            decryption.shown.set(None);
            match id {
                Some(id) => api::get_message(id).await.map(Some),
                None => Ok(None),
            }
        }
    });
    view! {
        <section class="reader" aria-label="Message">
            <Transition fallback=|| ()>
                {move || {
                    message
                        .get()
                        .map(|loaded| match loaded {
                            Ok(Some(message)) => {
                                let message = decryption
                                    .shown
                                    .get()
                                    .filter(|decrypted| decrypted.id == message.id)
                                    .unwrap_or(message);
                                view! { <Message message /> }.into_any()
                            }
                            Ok(None) => view! { <NothingSelected /> }.into_any(),
                            Err(error) => view! { <p class="reader-error">{error}</p> }.into_any(),
                        })
                }}
            </Transition>
        </section>
    }
}

/// The reader without a message: the logo and the keyboard shortcuts.
#[component]
fn NothingSelected() -> impl IntoView {
    view! {
        <div class="empty-state">
            <img class="empty-logo" src=LOGO alt="" />
            <h2>"No message selected"</h2>
            <p>"Choose a message from the list to read it here."</p>
            <dl class="shortcuts">
                <dt><kbd>"J"</kbd><kbd>"K"</kbd></dt>
                <dd>"Next and previous message"</dd>
                <dt><kbd>"R"</kbd></dt>
                <dd>"Reply"</dd>
                <dt><kbd>"C"</kbd></dt>
                <dd>"New message"</dd>
                <dt><kbd>"/"</kbd></dt>
                <dd>"Search"</dd>
            </dl>
        </div>
    }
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
    let from = message.from.unwrap_or_default();
    let sender = format::sender_name(&from);
    let sender = if sender.is_empty() {
        "(unknown sender)".to_owned()
    } else {
        sender
    };
    // For signed mail, the address the verdict vouches for, not one parsed from the list here.
    let vouched = message
        .security
        .signature
        .as_ref()
        .and_then(|signature| signature.sender.clone());
    let address = vouched.or_else(|| format::sender_address(&from));
    let avatar_class = format!("avatar tone-{}", format::avatar_tone(&sender));
    let initials = format::initials(&sender);
    view! {
        <MessageActions open />
        <div class="reader-scroll">
            <article class="message">
                <h2 class="message-subject">
                    {message.subject.unwrap_or_else(|| "(no subject)".to_owned())}
                </h2>
                <div class="message-head">
                    <div class=avatar_class aria-hidden="true">{initials}</div>
                    <div class="sender-block">
                        <div class="sender-line">
                            <span class="sender-name ellipsis" title=from.clone()>{sender}</span>
                            {address.map(|address| view! { <span class="sender-address ellipsis">{address}</span> })}
                            <span class="message-date">{date}</span>
                        </div>
                        {recipients("To", message.to)}
                        {recipients("Cc", message.cc)}
                    </div>
                </div>
                <SecurityStatus
                    security=message.security
                    header_protection=message.header_protection
                    message=message.id
                />
                <DomainStatus authentication=message.authentication message=message.id />
                <crate::invitation::InvitationCard message=message.id />
                <Attachments attachments=message.attachments />
                <MessageBody text=message.body_text html=message.sanitized_html />
            </article>
        </div>
    }
}

fn recipients(label: &'static str, value: Option<String>) -> impl IntoView {
    value.filter(|value| !value.trim().is_empty()).map(|value| {
        view! {
            <div class="recipients">
                <span class="recipient-label">{label}":"</span>
                {value}
            </div>
        }
    })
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
    let moving = RwSignal::new(false);
    let move_to = Callback::new(move |destination: i64| {
        moving.set(false);
        leptos::task::spawn_local(async move {
            leave(api::move_message(open.id, destination).await);
        });
    });
    let toggle = move |flag: &'static str| open.set_flag(ui, flag, !open.has(flag));
    let read_label = move || {
        if open.has(SEEN) {
            "Mark as unread"
        } else {
            "Mark as read"
        }
    };
    let flag_label = move || {
        if open.has(FLAGGED) {
            "Remove flag"
        } else {
            "Flag"
        }
    };
    view! {
        <div class="reader-toolbar" role="toolbar" aria-label="Message actions">
            <div class="toolbar-group">
                <button class="icon-button" aria-label="Reply" data-tooltip="Reply  R" data-shortcut="r" on:click=move |_| reply(ReplyKind::Reply)>
                    <Icon icon=icondata::LuReply />
                </button>
                <button class="icon-button" aria-label="Reply all" data-tooltip="Reply all" on:click=move |_| reply(ReplyKind::ReplyAll)>
                    <Icon icon=icondata::LuReplyAll />
                </button>
                <button class="icon-button" aria-label="Forward" data-tooltip="Forward" on:click=move |_| reply(ReplyKind::Forward)>
                    <Icon icon=icondata::LuForward />
                </button>
            </div>
            <span class="toolbar-divider"></span>
            <div class="toolbar-group">
                <button
                    class="icon-button"
                    aria-label=read_label
                    data-tooltip=read_label
                    aria-pressed=move || (!open.has(SEEN)).to_string()
                    on:click=move |_| toggle(SEEN)
                >
                    {move || if open.has(SEEN) { view! { <Icon icon=icondata::LuMailOpen /> } } else { view! { <Icon icon=icondata::LuMail /> } }}
                </button>
                <button
                    class="icon-button flag"
                    aria-label=flag_label
                    data-tooltip=flag_label
                    aria-pressed=move || open.has(FLAGGED).to_string()
                    on:click=move |_| toggle(FLAGGED)
                >
                    <Icon icon=icondata::LuFlag />
                </button>
            </div>
            <span class="toolbar-divider"></span>
            <div class="toolbar-group">
                <button class="icon-button" aria-label="Move to mailbox" data-tooltip="Move to…" on:click=move |_| moving.set(true)>
                    <Icon icon=icondata::LuFolderInput />
                </button>
                <button class="icon-button danger" aria-label="Delete" data-tooltip="Delete  ⌫" data-shortcut="Delete" on:click=delete>
                    <Icon icon=icondata::LuTrash2 />
                </button>
            </div>
        </div>
        <Modal open=moving on_close=move || moving.set(false)>
            <MoveDialog open move_to cancel=Callback::new(move |()| moving.set(false)) />
        </Modal>
    }
}

/// The other mailboxes of the message's account, to move it to one of them.
#[component]
fn MoveDialog(open: OpenMessage, move_to: Callback<i64>, cancel: Callback<()>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let targets = move || {
        let current = open.mailbox.get_value();
        ui.mailboxes.with(|all| {
            all.get(&open.account.get_value())
                .map_or_default(|mailboxes| mailbox_tree(mailboxes))
                .into_iter()
                .filter_map(|entry| {
                    let mailbox = entry.mailbox?;
                    (mailbox.name != current).then(|| {
                        let icon = mailbox_icon(&mailbox);
                        let id = mailbox.id;
                        let indent = format!("--depth: {}", entry.depth);
                        view! {
                            <li>
                                <button class="entry" style=indent on:click=move |_| move_to.run(id)>
                                    <Icon icon />
                                    <span class="label ellipsis">{entry.label}</span>
                                </button>
                            </li>
                        }
                    })
                })
                .collect_view()
        })
    };
    view! {
        <div class="dialog-body">
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuFolderInput /></div>
                <div>
                    <h3>"Move message"</h3>
                    <p>"Choose a mailbox in "{open.account.get_value()}"."</p>
                </div>
            </div>
            <ul class="move-list">{targets}</ul>
            <div class="dialog-actions">
                <button type="button" on:click=move |_| cancel.run(())>"Cancel"</button>
            </div>
        </div>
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
                    <div class="message-meta">
                        <div class="segmented" role="group" aria-label="Show the message as">
                            <button
                                data-view="text"
                                aria-pressed=move || (!show_html.get()).to_string()
                                on:click=move |_| show_html.set(false)
                            >
                                <Icon icon=icondata::LuAlignLeft />
                                "Text"
                            </button>
                            <button
                                data-view="html"
                                aria-pressed=move || show_html.get().to_string()
                                on:click=move |_| show_html.set(true)
                            >
                                <Icon icon=icondata::LuCode />
                                "HTML"
                            </button>
                        </div>
                    </div>
                }
            })}
        <hr class="message-divider" />
        {move || {
            if show_html.get() {
                view! {
                    <div class="body-view-html">
                        <iframe
                            class="html-body"
                            title="Message as HTML"
                            sandbox=""
                            srcdoc=html.get_value()
                        ></iframe>
                    </div>
                }
                    .into_any()
            } else {
                view! { <LinkedText text=text.get_value() /> }.into_any()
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
            <ul class="attachments" aria-label="Attachments">
                {attachments
                    .into_iter()
                    .map(|attachment| {
                        let name = attachment
                            .filename
                            .unwrap_or_else(|| "(unnamed)".to_owned());
                        let icon = if attachment.mime_type.starts_with("image/") {
                            icondata::LuImage
                        } else {
                            icondata::LuFileText
                        };
                        let details = format!("{} · {}", name, attachment.mime_type);
                        view! {
                            <li class="attachment-chip" title=details>
                                <span class="file-icon"><Icon icon /></span>
                                <span class="file-text">
                                    <span class="file-name ellipsis">{name}</span>
                                    <span class="file-size">{format::size(attachment.size)}</span>
                                </span>
                            </li>
                        }
                    })
                    .collect_view()}
            </ul>
        }
    })
}
