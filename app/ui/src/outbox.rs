//! Outgoing mail the SMTP server refused: shown above the list until the user retries,
//! edits or discards it, so a refused message is never lost silently.

use crate::api;
use crate::compose_api;
use crate::state::Ui;
use hermod_protocol::{ComposeOpen, FailedMail};
use leptos::prelude::*;
use leptos_icons::Icon;

/// The banner line of one refused message: its subject, or the recipients without one.
pub(crate) fn failed_title(mail: &FailedMail) -> String {
    let subject = mail
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|subject| !subject.is_empty());
    match subject {
        Some(subject) => format!("Not sent: {subject}"),
        None => format!("Not sent to {}", mail.recipients.join(", ")),
    }
}

/// One banner per refused message, with Retry, Edit and Discard; the backend leaves out the
/// one being edited in a compose window, so it cannot be retried besides.
#[component]
pub(crate) fn FailedMailBanners() -> impl IntoView {
    let ui = expect_context::<Ui>();
    view! {
        <For
            each=move || ui.failed_mail.get()
            key=|mail| mail.id
            children=move |mail| view! { <FailedMailBanner mail /> }
        />
    }
}

#[component]
fn FailedMailBanner(mail: FailedMail) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let id = mail.id;
    let busy = RwSignal::new(false);
    // Runs the action, then shows the outbox as it is now.
    let act = move |action: &'static str| {
        busy.set(true);
        leptos::task::spawn_local(async move {
            let result = match action {
                "retry" => api::retry_failed_mail(id).await,
                "discard" => api::discard_failed_mail(id).await,
                // Opened before the list reloads, so the banner of the mail goes.
                _ => match api::failed_mail_draft(id).await {
                    Ok(draft) => {
                        compose_api::open_compose(&ComposeOpen::New(Box::new(draft))).await
                    }
                    Err(message) => Err(message),
                },
            };
            ui.report(result);
            ui.load_failed_mail().await;
            busy.set(false);
        });
    };
    view! {
        <div class="banner error outbox-banner" role="alert">
            <Icon icon=icondata::LuCircleAlert />
            <div class="banner-text">
                <strong class="ellipsis" title=failed_title(&mail)>{failed_title(&mail)}</strong>
                <p>{format!("{}: {}", mail.account, mail.error)}</p>
                <div class="banner-actions">
                    <button class="small" disabled=busy on:click=move |_| act("retry")>
                        <Icon icon=icondata::LuRotateCw />
                        "Retry"
                    </button>
                    <button class="small ghost" disabled=busy on:click=move |_| act("edit")>
                        <Icon icon=icondata::LuPencil />
                        "Edit"
                    </button>
                    <button
                        class="small ghost danger-text"
                        disabled=busy
                        on:click=move |_| act("discard")
                    >
                        <Icon icon=icondata::LuTrash2 />
                        "Discard"
                    </button>
                </div>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(subject: Option<&str>) -> FailedMail {
        FailedMail {
            id: 1,
            account: "work".to_owned(),
            subject: subject.map(str::to_owned),
            recipients: vec!["bob@example.org".to_owned(), "carol@example.org".to_owned()],
            error: "550 no such user".to_owned(),
        }
    }

    #[test]
    fn title_names_the_subject_or_else_the_recipients() {
        assert_eq!(failed_title(&failed(Some(" Plans "))), "Not sent: Plans");
        assert_eq!(
            failed_title(&failed(Some(""))),
            "Not sent to bob@example.org, carol@example.org"
        );
        assert_eq!(
            failed_title(&failed(None)),
            "Not sent to bob@example.org, carol@example.org"
        );
    }
}
