//! The add-account dialog: IMAP server, user name and password.

use crate::api;
use crate::dialog::Modal;
use crate::state::Ui;
use hermod_protocol::NewAccount;
use leptos::prelude::*;

/// Default ports of the two connection kinds.
pub(crate) fn default_port(starttls: bool) -> u16 {
    if starttls { 143 } else { 993 }
}

#[component]
pub(crate) fn AddAccountDialog() -> impl IntoView {
    let ui = expect_context::<Ui>();
    view! {
        <Modal open=ui.adding_account on_close=move || ui.adding_account.set(false)>
            <AccountForm/>
        </Modal>
    }
}

#[component]
fn AccountForm() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let id = RwSignal::new(String::new());
    let host = RwSignal::new(String::new());
    let starttls = RwSignal::new(false);
    let port = RwSignal::new(default_port(false).to_string());
    let username = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let Ok(port) = port.get_untracked().trim().parse::<u16>() else {
            error.set(Some("The port must be a number up to 65535.".to_owned()));
            return;
        };
        let account = NewAccount {
            id: id.get_untracked(),
            host: host.get_untracked(),
            port,
            starttls: starttls.get_untracked(),
            username: username.get_untracked(),
            password: password.get_untracked(),
        };
        busy.set(true);
        leptos::task::spawn_local(async move {
            match api::add_account(&account).await {
                Ok(added) => {
                    if let Some(keyring_error) = added.keyring_error {
                        ui.notice.set(Some(format!(
                            "The OS keyring is unavailable ({keyring_error}); the password of \
                             {} is kept until Hermod quits.",
                            added.account.id
                        )));
                    }
                    ui.accounts.update(|accounts| accounts.push(added.account));
                    ui.adding_account.set(false);
                }
                Err(message) => error.set(Some(message)),
            }
            busy.set(false);
        });
    };
    let on_security = move |event| {
        let uses_starttls = event_target_value(&event) == "starttls";
        starttls.set(uses_starttls);
        port.set(default_port(uses_starttls).to_string());
    };
    view! {
        <form class="dialog-body form" on:submit=submit>
            <h3>"Add account"</h3>
            <label>"Name" <input required autofocus placeholder="work" bind:value=id/></label>
            <label>"IMAP server" <input required placeholder="imap.example.org" bind:value=host/></label>
            <div class="row">
                <label>
                    "Security"
                    <select on:change=on_security>
                        <option value="tls" selected>"TLS"</option>
                        <option value="starttls">"STARTTLS"</option>
                    </select>
                </label>
                <label>"Port" <input required inputmode="numeric" size="6" bind:value=port/></label>
            </div>
            <label>"User name" <input required autocomplete="username" bind:value=username/></label>
            <label>
                "Password"
                <input required type="password" autocomplete="current-password" bind:value=password/>
            </label>
            {move || error.get().map(|message| view! { <p class="error">{message}</p> })}
            <div class="dialog-actions">
                <button type="button" on:click=move |_| ui.adding_account.set(false)>"Cancel"</button>
                <button type="submit" class="primary" disabled=busy>"Add"</button>
            </div>
        </form>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starttls_uses_the_plain_imap_port() {
        assert_eq!(default_port(false), 993);
        assert_eq!(default_port(true), 143);
    }
}
