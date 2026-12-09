//! The add-account dialog: IMAP server, user name and password, and optionally the sender
//! address and SMTP server for sending.

use crate::api;
use crate::dialog::Modal;
use crate::state::{NoticeKind, Ui};
use hermod_protocol::NewAccount;
use leptos::prelude::*;
use leptos_icons::Icon;

/// Default IMAP ports of the two connection kinds.
pub(crate) fn default_port(starttls: bool) -> u16 {
    if starttls { 143 } else { 993 }
}

/// Default SMTP submission ports of the two connection kinds.
pub(crate) fn default_smtp_port(starttls: bool) -> u16 {
    if starttls { 587 } else { 465 }
}

fn parse_port(text: &str) -> Result<u16, String> {
    text.trim()
        .parse::<u16>()
        .map_err(|_| "A port must be a number up to 65535.".to_owned())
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
    let email = RwSignal::new(String::new());
    let display_name = RwSignal::new(String::new());
    let smtp_host = RwSignal::new(String::new());
    let smtp_starttls = RwSignal::new(true);
    let smtp_port = RwSignal::new(default_smtp_port(true).to_string());
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let ports = parse_port(&port.get_untracked())
            .and_then(|imap| Ok((imap, parse_port(&smtp_port.get_untracked())?)));
        let (port, smtp_port) = match ports {
            Ok(ports) => ports,
            Err(message) => {
                error.set(Some(message));
                return;
            }
        };
        let account = NewAccount {
            id: id.get_untracked(),
            host: host.get_untracked(),
            port,
            starttls: starttls.get_untracked(),
            username: username.get_untracked(),
            password: password.get_untracked(),
            email: email.get_untracked(),
            display_name: display_name.get_untracked(),
            smtp_host: smtp_host.get_untracked(),
            smtp_port,
            smtp_starttls: smtp_starttls.get_untracked(),
        };
        busy.set(true);
        leptos::task::spawn_local(async move {
            match api::add_account(&account).await {
                Ok(added) => {
                    if let Some(keyring_error) = added.keyring_error {
                        ui.notify(
                            NoticeKind::Info,
                            format!(
                                "The OS keyring is unavailable ({keyring_error}); the password \
                                 of {} is kept until Hermod quits.",
                                added.account.id
                            ),
                        );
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
    let on_smtp_security = move |event| {
        let uses_starttls = event_target_value(&event) == "starttls";
        smtp_starttls.set(uses_starttls);
        smtp_port.set(default_smtp_port(uses_starttls).to_string());
    };
    view! {
        <form class="dialog-body form account-form" on:submit=submit>
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuUserPlus /></div>
                <div>
                    <h3>"Add account"</h3>
                    <p>"Hermod connects to your mail server directly."</p>
                </div>
            </div>
            <label>"Account name" <input required autofocus placeholder="Work" bind:value=id /></label>
            <fieldset class="form-section">
                <legend>"Incoming mail (IMAP)"</legend>
                <div class="row-fields server">
                    <label>"Server" <input required placeholder="imap.example.org" bind:value=host /></label>
                    <label>
                        "Security"
                        <select on:change=on_security>
                            <option value="tls" selected>"TLS"</option>
                            <option value="starttls">"STARTTLS"</option>
                        </select>
                    </label>
                    <label>"Port" <input required inputmode="numeric" bind:value=port /></label>
                </div>
                <div class="row-fields equal">
                    <label>"User name" <input required autocomplete="username" bind:value=username /></label>
                    <label>
                        "Password"
                        <input required type="password" autocomplete="current-password" bind:value=password />
                    </label>
                </div>
            </fieldset>
            <fieldset class="form-section">
                <legend>"Sending (optional)"</legend>
                <div class="row-fields equal">
                    <label>"Your name" <input placeholder="Ada Lovelace" bind:value=display_name /></label>
                    <label>"Email address" <input type="email" placeholder="me@example.org" bind:value=email /></label>
                </div>
                <div class="row-fields server">
                    <label>"SMTP server" <input placeholder="smtp.example.org" bind:value=smtp_host /></label>
                    <label>
                        "Security"
                        <select on:change=on_smtp_security>
                            <option value="starttls" selected>"STARTTLS"</option>
                            <option value="tls">"TLS"</option>
                        </select>
                    </label>
                    <label>"Port" <input inputmode="numeric" bind:value=smtp_port /></label>
                </div>
                <p class="hint">"SMTP logs in with the user name and password above."</p>
            </fieldset>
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
            <div class="dialog-actions">
                <button type="button" on:click=move |_| ui.adding_account.set(false)>"Cancel"</button>
                <button type="submit" class="primary" disabled=busy>
                    {move || if busy.get() { "Adding…" } else { "Add account" }}
                </button>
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

    #[test]
    fn smtp_ports_follow_the_security() {
        assert_eq!(default_smtp_port(true), 587);
        assert_eq!(default_smtp_port(false), 465);
        assert_eq!(parse_port(" 587 "), Ok(587));
        assert!(parse_port("70000").is_err());
    }
}
