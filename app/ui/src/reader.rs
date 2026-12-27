//! The reader: actions (reply, flags, move, delete), headers, attachments and the body, as text
//! with clickable links or as sanitised HTML in a sandboxed iframe. The user's own Markdown
//! (written in Hermod) shows formatted the same way, its source a click away.

use crate::actions::{BulkSummary, MessageActions, OpenMessage};
use crate::address_menu::AddressMenu;
use crate::api;
use crate::authentication::{DomainBadges, DomainNotes, SenderDomain};
use crate::format;
use crate::icon::Icon;
use crate::links::{self, Block, Segment};
use crate::printing::{PrintBody, PrintDocument, Printing};
use crate::reading::{Attachments, HtmlChoice};
use crate::remote_images::{RemoteImagesBar, RemoteView};
use crate::security::{SecurityBadges, SecurityNotes};
use crate::sidebar::LOGO;
use crate::state::Ui;
use crate::triage::SEEN;
use hermod_protocol::{ComposeDraft, DisplayMessage, HeaderMailbox, HtmlPreference};
use leptos::prelude::*;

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
    let reload = crate::download::ReaderReload(RwSignal::new(0));
    provide_context(reload);
    let message = LocalResource::new(move || {
        let id = ui.message.get();
        // Read again once a download stored it whole.
        reload.0.track();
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
                            Ok(None) if ui.selection().with(|selection| selection.len() > 1) => {
                                view! { <BulkSummary /> }.into_any()
                            }
                            Ok(None) => view! { <NothingSelected /> }.into_any(),
                            Err(error) => view! { <p class="reader-error">{error}</p> }.into_any(),
                        })
                }}
            </Transition>
        </section>
    }
}

/// The reader without a message: the logo and the main keyboard shortcuts.
#[component]
fn NothingSelected() -> impl IntoView {
    let ui = expect_context::<Ui>();
    view! {
        <div class="empty-state">
            <img class="empty-logo" src=LOGO alt="" />
            <h2>"No message selected"</h2>
            <p>"Choose a message from the list to read it here."</p>
            <dl class="shortcuts">
                <dt><kbd>"J"</kbd><kbd>"K"</kbd></dt>
                <dd>"Next and previous message"</dd>
                <dt><kbd>"E"</kbd></dt>
                <dd>"Archive"</dd>
                <dt><kbd>"R"</kbd></dt>
                <dd>"Reply"</dd>
                <dt><kbd>"C"</kbd></dt>
                <dd>"New message"</dd>
                <dt><kbd>"/"</kbd></dt>
                <dd>"Search"</dd>
            </dl>
            <button class="link-button" on:click=move |_| ui.dialog().set(Some(crate::state::Dialog::Shortcuts))>
                "All shortcuts "<kbd>"?"</kbd>
            </button>
        </div>
    }
}

/// Opening a message reads it, at once or after the delay of the settings while it stays open.
/// One that is only back from the last time ([`crate::restore`]) waits for a click.
fn read_when_opened(ui: Ui, open: OpenMessage) {
    let delay = expect_context::<crate::settings::Settings>().mark_read_seconds();
    let read = move || {
        if delay == 0 {
            open.set_flag(ui, SEEN, true, false);
            return;
        }
        leptos::task::spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(delay.saturating_mul(1000)).await;
            if ui.message.get_untracked() == Some(open.id) {
                open.set_flag(ui, SEEN, true, false);
            }
        });
    };
    if !untrack(|| ui.restore().stays_unread(open.id)) {
        read();
        return;
    }
    Effect::new(move |done: Option<bool>| {
        let done = done.unwrap_or(false);
        if !done && !ui.restore().stays_unread(open.id) {
            // Left for another message, it was not clicked.
            if ui.message.get_untracked() == Some(open.id) {
                untrack(read);
            }
            return true;
        }
        done
    });
}

#[component]
fn Message(message: DisplayMessage) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let open = OpenMessage::new(
        ui,
        message.id,
        message.account.clone(),
        message.mailbox.clone(),
        message.flags.clone(),
    );
    if !open.has(SEEN) {
        read_when_opened(ui, open);
    }
    let date = message
        .date
        .map(|date| format::full_date(date, format::local_offset_seconds(date)));
    let from = message.from.unwrap_or_default();
    // A domain that is not plain ASCII shows as its A-label (`xn--…`), as links show their
    // host: its letters may imitate another domain.
    let idn_sender = message.idn_sender;
    let sender = match (&idn_sender, format::sender_address(&from)) {
        // Only an address, no name: the name line would show the look-alike.
        (Some(ascii), None) => ascii.clone(),
        _ => format::sender_name(&from),
    };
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
    // The address of a named sender as the backend parsed it (the joined text only for a
    // message without entries).
    let named_address = match message.from_mailboxes.first() {
        Some(first) => first.address.clone().filter(|_| first.name.is_some()),
        None => format::sender_address(&from),
    };
    let address = match &idn_sender {
        Some(ascii) if named_address.is_some() => Some(ascii.clone()),
        Some(_) => None,
        None => vouched.or_else(|| named_address.clone()),
    };
    let sender_address = address.clone();
    let rule_seed = (format::sender_address(&from), message.subject.clone());
    let kind = if message.own_markdown {
        BodyKind::Markdown
    } else if message.sanitized_html.is_some() {
        BodyKind::Html
    } else {
        BodyKind::Text
    };
    let remote = RemoteView::new(
        message.id,
        message.sanitized_html.unwrap_or_default(),
        message.remote_images,
    );
    // The sender's menu (add to contacts, write, copy) goes to the address shown, else to the
    // A-label of a bare look-alike address, else to the address parsed from the header (never
    // to text parsed from the shown name).
    let menu_address = address.clone().or_else(|| idn_sender.clone()).or_else(|| {
        message
            .from_mailboxes
            .first()
            .and_then(|first| first.address.clone())
    });
    let sender_name = Some(sender.clone()).filter(|name| Some(name) != menu_address.as_ref());
    let avatar_class = format!("avatar tone-{}", format::avatar_tone(&sender));
    let initials = format::initials(&sender);
    // The user's own Markdown shows formatted at once; HTML mail only as the user chose.
    let show_html = RwSignal::new(kind == BodyKind::Markdown);
    let subject = message.subject.unwrap_or_else(|| "(no subject)".to_owned());
    let print = print_action(
        ui,
        PrintDocument {
            subject: subject.clone(),
            headers: crate::printing::header_lines(
                // A look-alike domain prints as its A-label, as the reader shows it.
                Some(idn_sender.clone().unwrap_or_else(|| from.clone())),
                message.to.clone(),
                message.cc.clone(),
                date.clone(),
            ),
            body: PrintBody::Text(message.body_text.clone()),
        },
        show_html,
        remote,
    );
    // The verdicts show as badges on the sender line; what they open, and their warnings,
    // show under the addresses.
    let security = message.security;
    let header_protection = message.header_protection;
    let signature_open = RwSignal::new(false);
    let domain = SenderDomain::load(message.authentication, message.id);
    view! {
        // The subject and the actions share one bar above the scrolling message, so the
        // actions stay at hand and no row is left empty.
        <header class="reader-header">
            <h2 class="message-subject">{subject}</h2>
            <MessageActions open print rule_seed />
        </header>
        <div class="reader-scroll">
            <article class="message">
                <div class="message-head">
                    <div class=avatar_class aria-hidden="true">{initials}</div>
                    <div class="sender-block">
                        <div class="sender-line">
                            {match menu_address {
                                Some(menu_address) => view! {
                                    <AddressMenu name=sender_name address=menu_address class="sender-button">
                                        <span class="sender-name ellipsis" title=from.clone()>{sender}</span>
                                        {address.map(|address| view! { <span class="sender-address ellipsis">{address}</span> })}
                                    </AddressMenu>
                                }.into_any(),
                                None => view! {
                                    <span class="sender-name ellipsis" title=from.clone()>{sender}</span>
                                }.into_any(),
                            }}
                            <span class="message-badges">
                                <SecurityBadges
                                    security=security.clone()
                                    header_protection=header_protection.clone()
                                    signature_open
                                />
                                <DomainBadges domain />
                            </span>
                            <span class="message-date">{date}</span>
                        </div>
                        {idn_sender.map(|ascii| view! { <LookAlikeDomain ascii /> })}
                        {recipients("To", message.to, message.to_mailboxes)}
                        {recipients("Cc", message.cc, message.cc_mailboxes)}
                        <div class="message-notes">
                            <SecurityNotes security header_protection signature_open message=message.id />
                            <DomainNotes domain />
                        </div>
                    </div>
                </div>
                {match message.download_size {
                    Some(size) => {
                        view! {
                            <crate::download::DownloadByHand id=message.id account=message.account size />
                        }
                            .into_any()
                    }
                    None => {
                        view! {
                            <crate::invitation::InvitationCard message=message.id />
                            <Attachments message=message.id attachments=message.attachments />
                            <MessageBody
                                text=message.body_text
                                kind
                                show_html
                                remote
                                sender=sender_address
                            />
                        }
                            .into_any()
                    }
                }}
            </article>
        </div>
    }
}

/// Prints `document` with the body as shown now: the text, or the HTML as the frame has it
/// (with the remote images the user already loaded, never fetching any). Leaving the message
/// takes it out of the print view again.
fn print_action(
    ui: Ui,
    document: PrintDocument,
    show_html: RwSignal<bool>,
    remote: RemoteView,
) -> Callback<()> {
    let printing = expect_context::<Printing>().for_view();
    let document = StoredValue::new(document);
    Callback::new(move |()| {
        let mut document = document.get_value();
        if show_html.get_untracked() {
            document.body = PrintBody::Html(remote.html.get_untracked());
        }
        printing.print(ui, document);
    })
}

/// How many entries a long To or Cc line shows before "+N more".
const SHOWN_RECIPIENTS: usize = 4;

/// The To or Cc line from the entries the backend split: each address opens its menu, an
/// entry without one shows its name. A long line shows its first entries and "+N more",
/// which shows the rest. Without entries, the joined `value` shows as it is.
fn recipients(
    label: &'static str,
    value: Option<String>,
    mailboxes: Vec<HeaderMailbox>,
) -> impl IntoView {
    value.filter(|value| !value.trim().is_empty()).map(|value| {
        let count = mailboxes.len();
        // Folding away a single entry would save nothing.
        let foldable = count > SHOWN_RECIPIENTS + 1;
        let expanded = RwSignal::new(false);
        let entries = mailboxes
            .into_iter()
            .enumerate()
            .map(|(index, mailbox)| {
                let separator = (index + 1 < count).then_some(", ");
                let shown = match (mailbox.name, mailbox.address) {
                    (name, Some(address)) => {
                        let text = name
                            .as_ref()
                            .map_or_else(|| address.clone(), |name| format!("{name} <{address}>"));
                        view! { <AddressMenu name address>{text}</AddressMenu> }.into_any()
                    }
                    (name, None) => name.unwrap_or_default().into_any(),
                };
                let folded = foldable && index >= SHOWN_RECIPIENTS;
                view! {
                    <span class="recipient" class:folded=move || folded && !expanded.get()>
                        {shown}{separator}
                    </span>
                }
            })
            .collect_view();
        let more = foldable.then(|| {
            let hidden = count - SHOWN_RECIPIENTS;
            move || {
                (!expanded.get()).then(|| {
                    view! {
                        <button
                            type="button"
                            class="link-button more-recipients"
                            on:click=move |_| expanded.set(true)
                        >
                            {format!("+{hidden} more")}
                        </button>
                    }
                })
            }
        });
        let entries = if count == 0 {
            value.into_any()
        } else {
            entries.into_any()
        };
        view! {
            <div class="recipients">
                <span class="recipient-label">{label}":"</span>
                {entries}
                {more}
            </div>
        }
    })
}

/// What the body of the open message can be shown as.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BodyKind {
    /// Text only.
    Text,
    /// Text or HTML.
    Html,
    /// The user's own Markdown: formatted (rendered by the backend, cleaned like HTML) or as
    /// its source.
    Markdown,
}

/// The body as text or, if the message has HTML, as sanitised HTML in an iframe without
/// scripts and with a unique origin (`sandbox` without any allowance): text unless the user
/// chose to see mail from `sender` (its domain, or all mail) as HTML. The user's own Markdown
/// shows formatted the same way unless the user asks for its source. Links are routed through
/// the backend's confirmation, inline images are part of the HTML, and remote images only come
/// in as the backend fetched them (see [`RemoteImagesBar`]).
#[component]
fn MessageBody(
    text: String,
    kind: BodyKind,
    show_html: RwSignal<bool>,
    remote: RemoteView,
    sender: Option<String>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let preference = RwSignal::new(HtmlPreference::default());
    // A listed sender's images load once the HTML is shown.
    Effect::new(move || {
        if show_html.get() {
            remote.load_if_listed(ui);
        }
    });
    if kind == BodyKind::Html {
        let lookup = sender.clone().unwrap_or_default();
        leptos::task::spawn_local(async move {
            // Without the choice, the message stays text.
            if let Ok(found) = crate::reading::html_preference(&lookup).await {
                let _ = preference.try_set(found);
                if found.show_html() {
                    let _ = show_html.try_set(true);
                }
            }
        });
    }
    let text = StoredValue::new(text);
    let bar_sender = StoredValue::new(sender.clone());
    let markdown = kind == BodyKind::Markdown;
    let (text_label, text_icon, html_label, html_icon, frame_title) = if markdown {
        (
            "Markdown",
            icondata::LuCode,
            "Formatted",
            icondata::LuType,
            "Formatted message",
        )
    } else {
        (
            "Text",
            icondata::LuAlignLeft,
            "HTML",
            icondata::LuCode,
            "Message as HTML",
        )
    };
    view! {
        {(kind != BodyKind::Text)
            .then(|| {
                view! {
                    <div class="message-meta">
                        <hr class="message-divider" />
                        <div class="segmented" role="group" aria-label="Show the message as">
                            <button
                                data-view="text"
                                aria-pressed=move || (!show_html.get()).to_string()
                                on:click=move |_| show_html.set(false)
                            >
                                <Icon icon=text_icon />
                                {text_label}
                            </button>
                            <button
                                data-view="html"
                                aria-pressed=move || show_html.get().to_string()
                                on:click=move |_| show_html.set(true)
                            >
                                <Icon icon=html_icon />
                                {html_label}
                            </button>
                        </div>
                        {(!markdown)
                            .then(|| view! { <HtmlChoice sender=sender.clone() preference show_html /> })}
                    </div>
                }
            })}
        {(kind == BodyKind::Text).then(|| view! { <hr class="message-divider" /> })}
        {move || {
            if show_html.get() {
                view! {
                    <div class="body-view-html">
                        <RemoteImagesBar remote sender=bar_sender.get_value() />
                        <iframe
                            class="html-body"
                            title=frame_title
                            sandbox=""
                            srcdoc=move || remote.html.get()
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
    let parts = links::blocks(&text)
        .into_iter()
        .flat_map(|block| match block {
            Block::Rule => vec![view! { <hr class="body-rule"/> }.into_any()],
            Block::Text(text) => links::segments(text)
                .into_iter()
                .map(|segment| match segment {
                    Segment::Text(text) => text.into_any(),
                    Segment::Web(url) => view! { <TextLink url mail=false/> }.into_any(),
                    Segment::Mail(url) => view! { <TextLink url mail=true/> }.into_any(),
                })
                .collect(),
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

pub(crate) fn compose_to(ui: Ui, address: &str) {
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

/// The sender's domain is not plain ASCII: shown as its A-label, with why.
#[component]
fn LookAlikeDomain(ascii: String) -> impl IntoView {
    let domain = ascii
        .rsplit_once('@')
        .map_or(ascii.clone(), |(_, domain)| domain.to_owned());
    view! {
        <p class="security-note sender-idn" role="note">
            <Icon icon=icondata::LuTriangleAlert />
            {format!(
                "The sender's domain uses international letters and is shown as {domain}. \
                 Look-alike letters can imitate another domain; check it before you trust the \
                 message."
            )}
        </p>
    }
}
