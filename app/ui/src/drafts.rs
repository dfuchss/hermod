//! The Drafts mailbox: the drafts saved on this computer and the copies other clients left on
//! the server, newest first. A click opens one in a compose window (or brings forward the
//! window that has it); a draft can be discarded from here too, after a question. Encrypted
//! drafts show no subject or recipients until they are opened.

use crate::compose_api;
use crate::format;
use crate::icon::Icon;
use crate::message_list::MessageList;
use crate::state::Ui;
use crate::today::Today;
use hermod_protocol::{ComposeOpen, DraftSummary, MailboxSummary};
use leptos::prelude::*;

/// Whether `mailbox` is its account's Drafts mailbox, found as the engine finds it: by special
/// use, else by the name `Drafts` (also the local one of a POP3 account).
pub(crate) fn is_drafts(mailbox: &MailboxSummary, all: &[MailboxSummary]) -> bool {
    let marked = |candidate: &MailboxSummary| {
        candidate
            .special_use
            .as_deref()
            .is_some_and(|special_use| special_use.eq_ignore_ascii_case("\\Drafts"))
    };
    if all.iter().any(marked) {
        marked(mailbox)
    } else {
        mailbox.name.eq_ignore_ascii_case("Drafts")
    }
}

/// The account whose drafts the list shows instead of messages: while its Drafts mailbox is
/// open and nothing is searched. Read in a reactive context, it tracks them.
pub(crate) fn drafts_shown(ui: Ui) -> Option<String> {
    if !ui.query.with(|query| query.trim().is_empty()) {
        return None;
    }
    let open = ui.mailbox.get()?;
    ui.mailboxes.with(|all| {
        let mailboxes = all.get(&open.account)?;
        let mailbox = mailboxes.iter().find(|mailbox| mailbox.id == open.id)?;
        is_drafts(mailbox, mailboxes).then(|| open.account.clone())
    })
}

/// The message list, or the drafts while the Drafts mailbox is open (and nothing is searched).
#[component]
pub(crate) fn MailList() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let drafts_of = Memo::new(move |_| drafts_shown(ui));
    move || match drafts_of.get() {
        Some(account) => view! { <DraftList account /> }.into_any(),
        None => view! { <MessageList /> }.into_any(),
    }
}

#[component]
fn DraftList(account: String) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let drafts = RwSignal::new(None::<Vec<DraftSummary>>);
    let source = StoredValue::new(account);
    // The number of the latest load: an earlier one that answers later is stale.
    let loads = StoredValue::new(0_u64);
    Effect::new(move |_| {
        // Saved, sent or discarded drafts and synced copies reload the list.
        ui.drafts_revision.track();
        ui.mailbox.track();
        // Read now: the list may be gone by the time the task runs.
        let account = source.get_value();
        loads.update_value(|count| *count += 1);
        let load = loads.get_value();
        leptos::task::spawn_local(async move {
            let listed = compose_api::list_drafts(&account).await;
            if loads.try_get_value() != Some(load) {
                return;
            }
            if let Some(list) = ui.report(listed) {
                drafts.set(Some(list));
            }
        });
    });
    let confirming = RwSignal::new(None::<i64>);
    view! {
        <div class="draft-list" role="list" aria-label="Drafts">
            {move || match drafts.get() {
                None => None,
                Some(list) if list.is_empty() => Some(
                    view! {
                        <div class="empty-state list-empty">
                            <div class="empty-icon"><Icon icon=icondata::LuFilePen /></div>
                            <h2>"No drafts"</h2>
                            <p>"Messages you start and close without sending wait here."</p>
                        </div>
                    }
                        .into_any(),
                ),
                Some(list) => Some(
                    list.into_iter()
                        .map(|draft| view! { <DraftRow draft confirming /> })
                        .collect_view()
                        .into_any(),
                ),
            }}
        </div>
    }
}

#[component]
fn DraftRow(draft: DraftSummary, confirming: RwSignal<Option<i64>>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let today = expect_context::<Today>();
    let saved_at = draft.date;
    let date = move || {
        format::list_date(
            saved_at,
            today.now(),
            format::local_offset_seconds(saved_at),
        )
    };
    let subject = match (&draft.subject, draft.encrypted) {
        (Some(subject), _) if !subject.trim().is_empty() => subject.clone(),
        (None, true) => "Encrypted draft".to_owned(),
        _ => "(no subject)".to_owned(),
    };
    let to = if draft.to.trim().is_empty() {
        if draft.encrypted {
            "Opens after decryption".to_owned()
        } else {
            "No recipients yet".to_owned()
        }
    } else {
        format!("To {}", draft.to)
    };
    let open = match (draft.draft, draft.message) {
        (Some(id), _) => Some(ComposeOpen::Saved(id)),
        (None, Some(message)) => Some(ComposeOpen::OnServer(message)),
        (None, None) => None,
    };
    let saved = draft.draft;
    let elsewhere = saved.is_none();
    let open_draft = move |_| {
        if let Some(open) = open.clone() {
            leptos::task::spawn_local(async move {
                ui.report(compose_api::open_compose(&open).await);
            });
        }
    };
    view! {
        <div class="draft-row" role="listitem" class:encrypted=draft.encrypted>
            <button type="button" class="draft-open" on:click=open_draft>
                <span class="draft-icon">
                    {if draft.encrypted {
                        view! { <Icon icon=icondata::LuLock /> }.into_any()
                    } else {
                        view! { <Icon icon=icondata::LuFilePen /> }.into_any()
                    }}
                </span>
                <span class="draft-text">
                    <span class="draft-line">
                        <span class="draft-subject ellipsis">{subject}</span>
                        {draft.has_attachments.then(|| view! { <Icon icon=icondata::LuPaperclip /> })}
                        <span class="draft-date tabular">{date}</span>
                    </span>
                    <span class="draft-to ellipsis">
                        {to}
                        {elsewhere.then(|| view! { <span class="draft-badge">"From another device"</span> })}
                    </span>
                </span>
            </button>
            {saved.map(|id| view! { <DiscardDraft id confirming /> })}
        </div>
    }
}

/// The trash button of a saved draft, which asks first.
#[component]
fn DiscardDraft(id: i64, confirming: RwSignal<Option<i64>>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let discard = move |_| {
        confirming.set(None);
        leptos::task::spawn_local(async move {
            if ui.report(compose_api::discard_draft(id).await).is_some() {
                ui.drafts_revision.update(|revision| *revision += 1);
            }
        });
    };
    view! {
        <Show
            when=move || confirming.get() == Some(id)
            fallback=move || {
                view! {
                    <button
                        type="button"
                        class="icon-button draft-discard"
                        aria-label="Discard draft"
                        data-tooltip="Discard draft"
                        on:click=move |_| confirming.set(Some(id))
                    >
                        <Icon icon=icondata::LuTrash2 />
                    </button>
                }
            }
        >
            <span class="draft-confirm" role="alertdialog" aria-label="Discard draft?">
                <button type="button" class="ghost" on:click=move |_| confirming.set(None)>
                    "Keep"
                </button>
                <button type="button" class="danger-button" on:click=discard>"Discard"</button>
            </span>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mailbox(id: i64, name: &str, special_use: Option<&str>) -> MailboxSummary {
        MailboxSummary {
            id,
            account: "work".to_owned(),
            name: name.to_owned(),
            display_name: name.to_owned(),
            delimiter: None,
            special_use: special_use.map(str::to_owned),
            message_count: 0,
            unread_count: 0,
            synced: true,
            in_all_unread: false,
        }
    }

    #[test]
    fn the_drafts_mailbox_is_found_by_special_use_then_by_name() {
        let marked = [
            mailbox(1, "INBOX", None),
            mailbox(2, "Drafts", None),
            mailbox(3, "Entwürfe", Some("\\Drafts")),
        ];
        assert!(is_drafts(&marked[2], &marked));
        assert!(!is_drafts(&marked[1], &marked));
        let unmarked = [mailbox(1, "INBOX", None), mailbox(2, "drafts", None)];
        assert!(is_drafts(&unmarked[1], &unmarked));
        assert!(!is_drafts(&unmarked[0], &unmarked));
    }
}
