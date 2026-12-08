//! The reader: headers, attachments and the body as plain text (HTML rendering comes later).

use crate::api;
use crate::format;
use crate::state::Ui;
use hermod_protocol::{AttachmentSummary, DisplayMessage};
use leptos::prelude::*;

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

#[component]
fn Message(message: DisplayMessage) -> impl IntoView {
    let date = message
        .date
        .map(|date| format::full_date(date, format::local_offset_seconds(date)));
    view! {
        <article class="message">
            <h2>{message.subject.unwrap_or_else(|| "(no subject)".to_owned())}</h2>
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
            <pre class="body">{message.body_text}</pre>
        </article>
    }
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
