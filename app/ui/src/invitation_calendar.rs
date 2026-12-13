//! "Calendar for invitations" in a mail account's settings: where the answers to the
//! invitations that arrive in this account go (the default calendar, or one calendar of the
//! DAV accounts, only a synced, writable one). The choice has its own command and is saved
//! with the account form, when the user changed it. A calendar that is gone, switched off or
//! read-only is not offered; the engine then uses the default calendar.

use crate::tauri::call;
use hermod_protocol::{AccountCalendar, DavAccountSummary, DavCollection, DavCollectionKind};
use leptos::prelude::*;
use serde::Serialize;

/// The choice in an account form.
#[derive(Clone, Copy)]
pub(crate) struct InvitationCalendar {
    chosen: RwSignal<Option<AccountCalendar>>,
    changed: RwSignal<bool>,
}

#[derive(Serialize)]
struct ChooseArguments<'a> {
    account: &'a str,
    calendar: Option<AccountCalendar>,
}

#[derive(Serialize)]
struct AccountArgument<'a> {
    account: &'a str,
}

impl InvitationCalendar {
    pub(crate) fn new() -> Self {
        Self {
            chosen: RwSignal::new(None),
            changed: RwSignal::new(false),
        }
    }

    /// Saves the choice of the mail account `account` if the user changed it.
    pub(crate) async fn save(self, account: &str) -> Result<(), String> {
        if !self.changed.get_untracked() {
            return Ok(());
        }
        let calendar = self.chosen.get_untracked();
        call(
            "set_invitation_calendar",
            ChooseArguments { account, calendar },
        )
        .await
    }
}

/// The calendars that can take an answer: synced and writable, of DAV accounts that sync
/// calendars, with the DAV account's name, by name.
pub(crate) fn offered(accounts: &[DavAccountSummary]) -> Vec<(AccountCalendar, String)> {
    let mut offered: Vec<(AccountCalendar, String)> = accounts
        .iter()
        .filter(|account| account.sync_calendars)
        .flat_map(|account| {
            account
                .collections
                .iter()
                .filter(|calendar| usable(calendar))
                .map(|calendar| {
                    let choice = AccountCalendar {
                        account: account.id.clone(),
                        href: calendar.href.clone(),
                    };
                    (choice, format!("{} · {}", calendar.name, account.id))
                })
        })
        .collect();
    offered.sort_by_key(|(_, label)| label.to_lowercase());
    offered
}

fn usable(collection: &DavCollection) -> bool {
    collection.kind == DavCollectionKind::Calendar && collection.synced && !collection.read_only
}

/// The select, for the mail account `account`.
#[component]
pub(crate) fn InvitationCalendarField(account: String, state: InvitationCalendar) -> impl IntoView {
    let loaded = LocalResource::new(move || {
        let account = account.clone();
        async move {
            let dav = call::<Vec<DavAccountSummary>>("list_dav_accounts", ()).await?;
            let saved = call::<Option<AccountCalendar>>(
                "invitation_calendar",
                AccountArgument { account: &account },
            )
            .await?;
            Ok::<_, String>((dav, saved))
        }
    });
    view! {
        {move || loaded.get().and_then(Result::ok).map(|(dav, saved)| {
            let offered = offered(&dav);
            let position = saved.as_ref().and_then(|saved| {
                offered.iter().position(|(choice, _)| choice == saved)
            });
            let gone = saved.is_some() && position.is_none();
            let choices = StoredValue::new(offered.clone());
            let on_change = move |event: leptos::ev::Event| {
                let picked = event_target_value(&event)
                    .parse::<usize>()
                    .ok()
                    .and_then(|index| choices.with_value(|all| all.get(index).map(|(choice, _)| choice.clone())));
                state.chosen.set(picked);
                state.changed.set(true);
            };
            view! {
                <label>
                    "Calendar for invitations"
                    <select on:change=on_change>
                        <option value="" selected=position.is_none()>"Default calendar"</option>
                        {offered.into_iter().enumerate().map(|(index, (_, label))| view! {
                            <option value=index.to_string() selected=position == Some(index)>{label}</option>
                        }).collect_view()}
                    </select>
                    <span class="hint">
                        {if gone {
                            "The calendar chosen before is gone or switched off: answers go to the default calendar."
                        } else {
                            "Where your answers to invitations that arrive in this account put the event; the default calendar is the one set below, under Address books and calendars."
                        }}
                    </span>
                </label>
            }
        })}
    }
}
