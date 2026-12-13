//! Asks whether a DAV account should use the address its discovery was redirected to. The
//! login goes to that host, so the password is typed again, as when the address is edited.

use crate::dav_api;
use crate::dialog::Modal;
use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use crate::status::origin_of;
use leptos::prelude::*;

#[component]
pub(crate) fn RedirectDialog() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let request = ui.redirect_request();
    let close = move || request.set(None);
    view! {
        <Modal open=Signal::derive(move || request.with(Option::is_some)) on_close=close>
            {move || request.get().map(|(account, target)| view! { <RedirectForm account target /> })}
        </Modal>
    }
}

#[component]
fn RedirectForm(account: String, target: String) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let password = RwSignal::new(String::new());
    let origin = origin_of(&target);
    let title = format!("Use {origin}?");
    let intro = format!(
        "The server of {account} sends its contacts and calendars to {origin}. Your user name \
         and password will go to that server, so continue only if you expect this."
    );
    let button = format!("Use {origin}");
    let submit = {
        let (account, target) = (account.clone(), target.clone());
        move |event: leptos::ev::SubmitEvent| {
            event.prevent_default();
            let (account, target) = (account.clone(), target.clone());
            let typed = password.get_untracked();
            leptos::task::spawn_local(async move {
                if ui
                    .report(dav_api::confirm_dav_redirect(&account, &target, &typed).await)
                    .is_some()
                {
                    ui.toasts().update(|stack| stack.dismiss_redirect(&account));
                    ui.redirect_request().set(None);
                    ui.notify(NoticeKind::Info, format!("{account} uses the new address"));
                }
            });
        }
    };
    view! {
        <form class="dialog-body form" on:submit=submit>
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuTriangleAlert /></div>
                <div>
                    <h3>{title}</h3>
                    <p>{intro}</p>
                </div>
            </div>
            <label>
                {format!("Password for {account}")}
                <input required autofocus type="password" autocomplete="current-password" bind:value=password />
            </label>
            <div class="dialog-actions">
                <button type="button" on:click=move |_| ui.redirect_request().set(None)>"Cancel"</button>
                <button type="submit" class="primary">{button}</button>
            </div>
        </form>
    }
}
