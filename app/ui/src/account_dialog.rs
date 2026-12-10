//! The add-account dialog: the IMAP or POP3 server (with what happens to mail on a POP3
//! server), user name and password, and optionally the sender address and SMTP server for
//! sending. Or, switched to contacts and calendars, a DAV account (see `dav_dialog`).

use crate::api;
use crate::dav_dialog::DavAccountForm;
use crate::dialog::Modal;
use crate::state::{NoticeKind, Ui};
use hermod_protocol::{NewAccount, PopOptions};
use leptos::prelude::*;
use leptos_icons::Icon;

/// Default incoming ports: IMAP 993/143, POP3 995/110 (TLS or STARTTLS).
pub(crate) fn default_port(pop3: bool, starttls: bool) -> u16 {
    match (pop3, starttls) {
        (false, false) => 993,
        (false, true) => 143,
        (true, false) => 995,
        (true, true) => 110,
    }
}

/// Days after which POP3 mail is deleted from the server, if the user turns that on.
const DEFAULT_DELETE_AFTER_DAYS: &str = "14";

/// The POP3 choices of the form.
#[derive(Clone, Copy)]
struct PopChoices {
    pop3: RwSignal<bool>,
    leave_on_server: RwSignal<bool>,
    delete_after: RwSignal<bool>,
    days: RwSignal<String>,
    delete_when_deleted: RwSignal<bool>,
}

impl PopChoices {
    fn new() -> Self {
        Self {
            pop3: RwSignal::new(false),
            leave_on_server: RwSignal::new(true),
            delete_after: RwSignal::new(false),
            days: RwSignal::new(DEFAULT_DELETE_AFTER_DAYS.to_owned()),
            delete_when_deleted: RwSignal::new(false),
        }
    }

    /// The options to send; None for an IMAP account.
    fn options(self) -> Result<Option<PopOptions>, String> {
        if !self.pop3.get_untracked() {
            return Ok(None);
        }
        let leave_on_server = self.leave_on_server.get_untracked();
        let delete_after_days = if leave_on_server && self.delete_after.get_untracked() {
            Some(parse_days(&self.days.get_untracked())?)
        } else {
            None
        };
        Ok(Some(PopOptions {
            leave_on_server,
            delete_after_days,
            delete_when_deleted_locally: leave_on_server
                && self.delete_when_deleted.get_untracked(),
        }))
    }
}

fn parse_days(text: &str) -> Result<u32, String> {
    text.trim()
        .parse::<u32>()
        .ok()
        .filter(|days| (1..=3650).contains(days))
        .ok_or_else(|| "Days must be a number from 1 to 3650.".to_owned())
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
    let contacts = RwSignal::new(false);
    view! {
        <Modal open=ui.adding_account() on_close=move || ui.adding_account().set(false)>
            <Show
                when=move || contacts.get()
                fallback=move || view! { <AccountForm contacts/> }
            >
                <DavAccountForm contacts/>
            </Show>
        </Modal>
    }
}

/// Mail or contacts and calendars: which kind of account the dialog adds.
#[component]
pub(crate) fn AccountKindPicker(contacts: RwSignal<bool>) -> impl IntoView {
    view! {
        <div class="segmented account-kind" role="group" aria-label="Kind of account">
            <button
                type="button"
                aria-pressed=move || (!contacts.get()).to_string()
                on:click=move |_| contacts.set(false)
            >
                <Icon icon=icondata::LuMail />
                "Mail"
            </button>
            <button
                type="button"
                data-kind="contacts"
                aria-pressed=move || contacts.get().to_string()
                on:click=move |_| contacts.set(true)
            >
                <Icon icon=icondata::LuCalendarDays />
                "Contacts & calendars"
            </button>
        </div>
    }
}

#[component]
fn AccountForm(contacts: RwSignal<bool>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let id = RwSignal::new(String::new());
    let host = RwSignal::new(String::new());
    let starttls = RwSignal::new(false);
    let pop = PopChoices::new();
    let port = RwSignal::new(default_port(false, false).to_string());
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
        let checked = parse_port(&port.get_untracked()).and_then(|incoming| {
            let smtp = parse_port(&smtp_port.get_untracked())?;
            Ok((incoming, smtp, pop.options()?))
        });
        let (port, smtp_port, pop3) = match checked {
            Ok(checked) => checked,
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
            pop3,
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
                    ui.adding_account().set(false);
                }
                Err(message) => error.set(Some(message)),
            }
            busy.set(false);
        });
    };
    let on_security = move |event| {
        let uses_starttls = event_target_value(&event) == "starttls";
        starttls.set(uses_starttls);
        port.set(default_port(pop.pop3.get_untracked(), uses_starttls).to_string());
    };
    let choose_protocol = move |pop3: bool| {
        pop.pop3.set(pop3);
        port.set(default_port(pop3, starttls.get_untracked()).to_string());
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
            <AccountKindPicker contacts />
            <label>"Account name" <input required autofocus placeholder="Work" bind:value=id /></label>
            <fieldset class="form-section">
                <legend>"Incoming mail"</legend>
                <ProtocolPicker pop3=pop.pop3 choose=choose_protocol />
                <div class="row-fields server">
                    <label>
                        "Server"
                        <input
                            required
                            placeholder=move || if pop.pop3.get() { "pop.example.org" } else { "imap.example.org" }
                            bind:value=host
                        />
                    </label>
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
                <Show when=move || pop.pop3.get()>
                    <PopOptionsFields pop />
                </Show>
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
                <button type="button" on:click=move |_| ui.adding_account().set(false)>"Cancel"</button>
                <button type="submit" class="primary" disabled=busy>
                    {move || if busy.get() { "Adding…" } else { "Add account" }}
                </button>
            </div>
        </form>
    }
}

/// IMAP or POP3, with a line on what the choice means.
#[component]
fn ProtocolPicker(pop3: RwSignal<bool>, choose: impl Fn(bool) + Copy + 'static) -> impl IntoView {
    view! {
        <div class="protocol-row">
            <div class="segmented" role="group" aria-label="Incoming mail protocol">
                <button
                    type="button"
                    data-protocol="imap"
                    aria-pressed=move || (!pop3.get()).to_string()
                    on:click=move |_| choose(false)
                >
                    "IMAP"
                </button>
                <button
                    type="button"
                    data-protocol="pop3"
                    aria-pressed=move || pop3.get().to_string()
                    on:click=move |_| choose(true)
                >
                    "POP3"
                </button>
            </div>
            <p class="hint">
                {move || {
                    if pop3.get() {
                        "Mail is downloaded; its folders live on this computer only."
                    } else {
                        "Mail stays on the server, in sync on every device."
                    }
                }}
            </p>
        </div>
    }
}

/// What happens to mail on the POP3 server.
#[component]
fn PopOptionsFields(pop: PopChoices) -> impl IntoView {
    let leave = pop.leave_on_server;
    view! {
        <div class="pop-options">
            <label class="check-row">
                <input type="checkbox" bind:checked=leave />
                "Leave a copy on the server"
            </label>
            <Show
                when=move || leave.get()
                fallback=|| {
                    view! {
                        <p class="hint pop-note">
                            <Icon icon=icondata::LuShieldCheck />
                            "Hermod deletes each message from the server once it is stored safely here."
                        </p>
                    }
                }
            >
                <div class="nested">
                    <label class="check-row">
                        <input type="checkbox" bind:checked=pop.delete_after />
                        "Delete from the server after"
                        <input
                            class="days"
                            inputmode="numeric"
                            aria-label="Days"
                            disabled=move || !pop.delete_after.get()
                            bind:value=pop.days
                        />
                        "days"
                    </label>
                    <label class="check-row">
                        <input type="checkbox" bind:checked=pop.delete_when_deleted />
                        "Delete from the server when I delete it here"
                    </label>
                </div>
            </Show>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incoming_ports_follow_protocol_and_security() {
        assert_eq!(default_port(false, false), 993);
        assert_eq!(default_port(false, true), 143);
        assert_eq!(default_port(true, false), 995);
        assert_eq!(default_port(true, true), 110);
    }

    #[test]
    fn days_are_checked() {
        assert_eq!(parse_days(" 30 "), Ok(30));
        assert!(parse_days("0").is_err());
        assert!(parse_days("soon").is_err());
    }

    #[test]
    fn smtp_ports_follow_the_security() {
        assert_eq!(default_smtp_port(true), 587);
        assert_eq!(default_smtp_port(false), 465);
        assert_eq!(parse_port(" 587 "), Ok(587));
        assert!(parse_port("70000").is_err());
    }
}
