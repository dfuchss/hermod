//! The add-account dialog: first the address, whose server settings Hermod looks up (see
//! `discovery`), or straight to typing them in; then the form: the IMAP or POP3 server (with
//! what happens to mail on a POP3 server), user name and password, and optionally the sender
//! address and SMTP server for sending. Once a sending account is added, its own `OpenPGP` key
//! (see `key_setup`). Or, switched to contacts and calendars, a DAV account (see `dav_dialog`),
//! filled in with a server the search found.

use crate::api;
use crate::dav_dialog::DavAccountForm;
use crate::dialog::Modal;
use crate::discovery::{
    EmailStep, FoundSummary, Prefill, address_domain, hosts_to_confirm, may_save,
};
use crate::errors::{ErrorKind, readable, sentence};
use crate::key_setup::KeySetup;
use crate::state::{NoticeKind, Ui};
use crate::technical_text::technical_text;
use hermod_protocol::{
    AccountSummary, AddedAccount, Discovery, FoundDav, LoginFailure, LoginServer, NewAccount,
    PopOptions,
};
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
pub(crate) struct PopChoices {
    pop3: RwSignal<bool>,
    leave_on_server: RwSignal<bool>,
    delete_after: RwSignal<bool>,
    days: RwSignal<String>,
    delete_when_deleted: RwSignal<bool>,
}

impl PopChoices {
    fn new(pop3: bool) -> Self {
        Self {
            pop3: RwSignal::new(pop3),
            leave_on_server: RwSignal::new(true),
            delete_after: RwSignal::new(false),
            days: RwSignal::new(DEFAULT_DELETE_AFTER_DAYS.to_owned()),
            delete_when_deleted: RwSignal::new(false),
        }
    }

    /// The choices of a configured account (None: an IMAP account).
    pub(crate) fn of(options: Option<PopOptions>) -> Self {
        let Some(options) = options else {
            return Self::new(false);
        };
        Self {
            pop3: RwSignal::new(true),
            leave_on_server: RwSignal::new(options.leave_on_server),
            delete_after: RwSignal::new(options.delete_after_days.is_some()),
            days: RwSignal::new(options.delete_after_days.map_or_else(
                || DEFAULT_DELETE_AFTER_DAYS.to_owned(),
                |days| days.to_string(),
            )),
            delete_when_deleted: RwSignal::new(options.delete_when_deleted_locally),
        }
    }

    /// Tracks every choice.
    pub(crate) fn track(self) {
        self.pop3.track();
        self.leave_on_server.track();
        self.delete_after.track();
        self.days.track();
        self.delete_when_deleted.track();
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

pub(crate) fn parse_port(text: &str) -> Result<u16, String> {
    text.trim()
        .parse::<u16>()
        .map_err(|_| "A port must be a number up to 65535.".to_owned())
}

/// Where the mail side of the dialog is: the address step, the form (with what the search
/// found, if it ran), or the own key of the account just added.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stage {
    Address,
    Form(Option<Box<Discovery>>),
    Keys(String),
}

#[component]
pub(crate) fn AddAccountDialog() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let contacts = RwSignal::new(false);
    let stage = RwSignal::new(Stage::Address);
    let address = RwSignal::new(String::new());
    // A contacts and calendars server the search found, for the DAV form.
    let found_dav = RwSignal::new(None::<FoundDav>);
    Effect::new(move |_| {
        if ui.adding_account().get() {
            stage.set(Stage::Address);
            found_dav.set(None);
        }
    });
    let mail = move || match stage.get() {
        Stage::Address => view! {
            <AddressStep contacts address stage found_dav />
        }
        .into_any(),
        Stage::Form(discovery) => view! {
            <AccountForm contacts discovery=discovery.map(|found| *found) stage found_dav address />
        }
        .into_any(),
        Stage::Keys(account) => {
            view! { <KeySetup account done=move || after_account(ui, contacts, found_dav) /> }
                .into_any()
        }
    };
    view! {
        <Modal open=ui.adding_account() on_close=move || ui.adding_account().set(false)>
            <Show when=move || contacts.get() fallback=mail>
                <DavAccountForm contacts prefill=found_dav.get_untracked() />
            </Show>
        </Modal>
    }
}

/// After the account (and its key): contacts and calendars the search found, else done.
fn after_account(ui: Ui, contacts: RwSignal<bool>, found_dav: RwSignal<Option<FoundDav>>) {
    if found_dav.get_untracked().is_some() {
        contacts.set(true);
    } else {
        ui.adding_account().set(false);
    }
}

/// The first step: the address and the search for its settings.
#[component]
fn AddressStep(
    contacts: RwSignal<bool>,
    address: RwSignal<String>,
    stage: RwSignal<Stage>,
    found_dav: RwSignal<Option<FoundDav>>,
) -> impl IntoView {
    let done = move |discovery: Option<Discovery>| {
        let dav = discovery
            .as_ref()
            .and_then(|discovery| discovery.settings.as_ref()?.dav.clone());
        found_dav.set(dav);
        stage.set(Stage::Form(discovery.map(Box::new)));
    };
    view! {
        <div class="dialog-body form account-form">
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuUserPlus /></div>
                <div>
                    <h3>"Add account"</h3>
                    <p>"Enter your address; Hermod finds your mail server's settings."</p>
                </div>
            </div>
            <AccountKindPicker contacts />
            <EmailStep address done />
        </div>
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

/// Lists the added account and says if its password could not be stored.
fn list_added(ui: Ui, added: AddedAccount) {
    if let Some(keyring_error) = added.keyring_error {
        ui.notify(
            NoticeKind::Info,
            format!(
                "The OS keyring is unavailable ({keyring_error}); the password of {} is kept \
                 until Hermod quits.",
                added.account.id
            ),
        );
    }
    ui.accounts.update(|accounts| accounts.push(added.account));
}

/// What to tell the user about a failed login: which server it was, what to check and the
/// `outcome` (what was not done).
pub(crate) fn login_failure_text(failure: &LoginFailure, outcome: &str) -> String {
    let server = match failure.server {
        LoginServer::Incoming => "incoming mail server",
        LoginServer::Sending => "sending server (SMTP)",
    };
    let kind = if failure.refused {
        ErrorKind::Password
    } else {
        readable(&failure.reason).kind
    };
    let problem = match kind {
        ErrorKind::Password => {
            format!("The {server} refused the user name or password. Check both, then try again.")
        }
        ErrorKind::Offline => format!(
            "The {server} can't be reached. Check its name and port and your internet \
             connection, then try again."
        ),
        ErrorKind::Certificate => format!(
            "The certificate of the {server} isn't trusted, so Hermod did not log in. Check the \
             server's name."
        ),
        _ => format!(
            "The login to the {server} failed. {}",
            sentence(failure.reason.trim())
        ),
    };
    format!("{problem} {outcome}")
}

/// The user's name as the first account that has one sends it; empty without such an account.
fn own_name(accounts: &[AccountSummary]) -> String {
    accounts
        .iter()
        .filter_map(|account| account.sender_name.as_deref())
        .map(str::trim)
        .find(|name| !name.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// The form's error, scrolled to where the user sees it.
#[component]
pub(crate) fn FormError(error: RwSignal<Option<String>>) -> impl IntoView {
    move || {
        error.get().map(|message| {
            let line = NodeRef::<leptos::html::P>::new();
            line.on_load(|line| line.scroll_into_view());
            view! {
                <p class="form-error" role="alert" node_ref=line>
                    <Icon icon=icondata::LuCircleAlert />
                    {message}
                </p>
            }
        })
    }
}

#[component]
fn AccountForm(
    contacts: RwSignal<bool>,
    discovery: Option<Discovery>,
    stage: RwSignal<Stage>,
    found_dav: RwSignal<Option<FoundDav>>,
    address: RwSignal<String>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let prefill = discovery
        .as_ref()
        .map_or_else(|| Prefill::manual(&address.get_untracked()), Prefill::found);
    let fields = Fields::new(
        &prefill,
        ui.accounts.with_untracked(|known| own_name(known)),
    );
    let pop = PopChoices::new(prefill.pop3);
    let password = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    // What the form does right now, as its button says it.
    let busy = RwSignal::new(None::<&'static str>);
    // The account whose login failed last: it can be added all the same, as it was checked.
    let failed = RwSignal::new(None::<NewAccount>);
    let trusted = RwSignal::new(false);
    // The form replaces the address step in an open dialog, where `autofocus` does nothing.
    let name = NodeRef::<leptos::html::Input>::new();
    name.on_load(|name| {
        let _ = name.focus();
    });
    let settings = discovery.as_ref().and_then(|found| found.settings.clone());
    let domain = discovery
        .as_ref()
        .map_or_else(String::new, |found| address_domain(&found.address));
    let found = settings.clone();
    // The servers to confirm, as the form is now: an edit re-checks them.
    let foreign = Memo::new(move |_| {
        found.as_ref().map_or_else(Vec::new, |found| {
            hosts_to_confirm(found, &domain, &[fields.host.get(), fields.smtp_host.get()])
        })
    });
    // A confirmation is for the servers it named only.
    Effect::new(move |previous: Option<()>| {
        foreign.with(|_| ());
        if previous.is_some() {
            trusted.set(false);
        }
    });
    let allowed = Memo::new(move |_| {
        settings
            .as_ref()
            .is_none_or(|found| foreign.with(|hosts| may_save(Some(found), hosts, trusted.get())))
    });
    // Only for what was checked: after an edit, the login is tried again first.
    let may_skip_check = Memo::new(move |_| {
        fields.track();
        pop.track();
        password.track();
        failed.with(|failed| {
            failed.is_some() && *failed == fields.account(pop, password.get_untracked()).ok()
        })
    });
    let add = move |unchecked: bool| {
        error.set(None);
        failed.set(None);
        let account = match fields.account(pop, password.get_untracked()) {
            Ok(account) => account,
            Err(message) => {
                error.set(Some(message));
                return;
            }
        };
        busy.set(Some(if unchecked {
            "Adding…"
        } else {
            "Checking…"
        }));
        leptos::task::spawn_local(async move {
            if !unchecked {
                let checked = api::check_account_login(&account).await;
                // Closed or left while it was checked: that called the adding off.
                if busy.try_get_untracked().is_none() {
                    return;
                }
                let problem = match checked {
                    Ok(None) => None,
                    Ok(Some(failure)) => {
                        let _ = failed.try_set(Some(account.clone()));
                        Some(login_failure_text(&failure, "The account was not added."))
                    }
                    Err(message) => Some(message),
                };
                if problem.is_some() {
                    let _ = busy.try_set(None);
                    let _ = error.try_set(problem);
                    return;
                }
                let _ = busy.try_set(Some("Adding…"));
            }
            let result = api::add_account(&account).await;
            // The dialog may have been closed meanwhile (or be back at the address), its
            // form's signals with it.
            let form_open = busy.try_set(None).is_none();
            match result {
                Ok(added) => {
                    let id = added.account.id.clone();
                    let sending = added.account.sender.is_some();
                    list_added(ui, added);
                    if !form_open {
                        ui.notify(NoticeKind::Success, format!("Added {id}."));
                    } else if sending {
                        // Its own key next, then contacts and calendars the search found.
                        ui.notify(NoticeKind::Success, format!("Added {id}."));
                        stage.set(Stage::Keys(id));
                    } else if found_dav.get_untracked().is_some() {
                        // The search also found contacts and calendars: offer them next.
                        ui.notify(NoticeKind::Success, format!("Added {id}."));
                        contacts.set(true);
                    } else {
                        ui.adding_account().set(false);
                    }
                }
                Err(message) => {
                    let _ = error.try_set(Some(message));
                }
            }
        });
    };
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        add(false);
    };
    view! {
        <form class="dialog-body form account-form" on:submit=submit>
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuUserPlus /></div>
                <div>
                    <h3>"Add account"</h3>
                    <p>"Check the settings, then add the account; Hermod logs in to your servers directly before it saves anything."</p>
                </div>
                <button type="button" class="change-address" on:click=move |_| stage.set(Stage::Address)>
                    <Icon icon=icondata::LuArrowLeft />
                    "Change address"
                </button>
            </div>
            <AccountKindPicker contacts />
            {discovery.map(|discovery| view! { <FoundSummary discovery foreign trusted /> })}
            <label>"Account name" <input required node_ref=name placeholder="Work" bind:value=fields.id /></label>
            <IncomingFields fields pop password />
            <SendingFields fields />
            <FormError error />
            <div class="dialog-actions">
                <button type="button" on:click=move |_| ui.adding_account().set(false)>"Cancel"</button>
                <Show when=move || may_skip_check.get()>
                    <button type="button" disabled=move || busy.get().is_some() || !allowed.get() on:click=move |_| add(true)>
                        "Add without checking"
                    </button>
                </Show>
                <button type="submit" class="primary" disabled=move || busy.get().is_some() || !allowed.get()>
                    {move || busy.get().unwrap_or("Add account")}
                </button>
            </div>
        </form>
    }
}

/// The form's fields (but the password and the POP3 choices); the account dialog's and the
/// settings' edit form's.
#[derive(Clone, Copy)]
pub(crate) struct Fields {
    id: RwSignal<String>,
    host: RwSignal<String>,
    starttls: RwSignal<bool>,
    port: RwSignal<String>,
    username: RwSignal<String>,
    email: RwSignal<String>,
    display_name: RwSignal<String>,
    smtp_host: RwSignal<String>,
    smtp_starttls: RwSignal<bool>,
    smtp_port: RwSignal<String>,
    smtp_username: RwSignal<String>,
}

impl Fields {
    fn new(prefill: &Prefill, display_name: String) -> Self {
        Self {
            id: RwSignal::new(prefill.id.clone()),
            host: RwSignal::new(prefill.host.clone()),
            starttls: RwSignal::new(prefill.starttls),
            port: RwSignal::new(prefill.port.to_string()),
            username: RwSignal::new(prefill.username.clone()),
            email: RwSignal::new(prefill.email.clone()),
            display_name: RwSignal::new(display_name),
            smtp_host: RwSignal::new(prefill.smtp_host.clone()),
            smtp_starttls: RwSignal::new(prefill.smtp_starttls),
            smtp_port: RwSignal::new(prefill.smtp_port.to_string()),
            smtp_username: RwSignal::new(String::new()),
        }
    }

    /// The fields of a configured account's edit form.
    pub(crate) fn of(form: &NewAccount) -> Self {
        Self {
            id: RwSignal::new(form.id.clone()),
            host: RwSignal::new(form.host.clone()),
            starttls: RwSignal::new(form.starttls),
            port: RwSignal::new(form.port.to_string()),
            username: RwSignal::new(form.username.clone()),
            email: RwSignal::new(form.email.clone()),
            display_name: RwSignal::new(form.display_name.clone()),
            smtp_host: RwSignal::new(form.smtp_host.clone()),
            smtp_starttls: RwSignal::new(form.smtp_starttls),
            smtp_port: RwSignal::new(form.smtp_port.to_string()),
            smtp_username: RwSignal::new(form.smtp_username.clone()),
        }
    }

    /// Tracks every field.
    pub(crate) fn track(self) {
        for text in [
            self.id,
            self.host,
            self.port,
            self.username,
            self.email,
            self.display_name,
            self.smtp_host,
            self.smtp_port,
            self.smtp_username,
        ] {
            text.track();
        }
        self.starttls.track();
        self.smtp_starttls.track();
    }

    /// The incoming and the SMTP server as typed now.
    pub(crate) fn hosts(self) -> [String; 2] {
        [self.host.get(), self.smtp_host.get()]
    }

    /// The incoming and the SMTP user name as typed now (the SMTP one empty: the same).
    pub(crate) fn usernames(self) -> [String; 2] {
        [self.username.get(), self.smtp_username.get()]
    }

    /// The account to add, if the ports and POP3 options are valid.
    pub(crate) fn account(self, pop: PopChoices, password: String) -> Result<NewAccount, String> {
        let port = parse_port(&self.port.get_untracked())?;
        let smtp_port = parse_port(&self.smtp_port.get_untracked())?;
        Ok(NewAccount {
            id: self.id.get_untracked(),
            host: self.host.get_untracked(),
            port,
            starttls: self.starttls.get_untracked(),
            pop3: pop.options()?,
            username: self.username.get_untracked(),
            password,
            email: self.email.get_untracked(),
            display_name: self.display_name.get_untracked(),
            smtp_host: self.smtp_host.get_untracked(),
            smtp_port,
            smtp_starttls: self.smtp_starttls.get_untracked(),
            smtp_username: self.smtp_username.get_untracked(),
        })
    }
}

/// The incoming server, user name and password. `password_needed` is for the edit form of a
/// configured account: its protocol stays, and the password (empty: unchanged) is only needed
/// when it would go to another server or user.
#[component]
pub(crate) fn IncomingFields(
    fields: Fields,
    pop: PopChoices,
    password: RwSignal<String>,
    #[prop(optional, into)] password_needed: Option<Signal<bool>>,
) -> impl IntoView {
    let on_security = move |event| {
        let uses_starttls = event_target_value(&event) == "starttls";
        fields.starttls.set(uses_starttls);
        fields
            .port
            .set(default_port(pop.pop3.get_untracked(), uses_starttls).to_string());
    };
    let choose_protocol = move |pop3: bool| {
        pop.pop3.set(pop3);
        fields
            .port
            .set(default_port(pop3, fields.starttls.get_untracked()).to_string());
    };
    let editing = password_needed.is_some();
    let starttls = fields.starttls;
    view! {
        <fieldset class="form-section">
            <legend>{move || match (editing, pop.pop3.get()) {
                (false, _) => "Incoming mail",
                (true, false) => "Incoming mail (IMAP)",
                (true, true) => "Incoming mail (POP3)",
            }}</legend>
            {(!editing).then(|| view! { <ProtocolPicker pop3=pop.pop3 choose=choose_protocol /> })}
            <div class="row-fields server">
                <label>
                    "Server"
                    <input
                        {..technical_text()}
                        required
                        placeholder=move || if pop.pop3.get() { "pop.example.org" } else { "imap.example.org" }
                        bind:value=fields.host
                    />
                </label>
                <label>
                    "Security"
                    <select on:change=on_security>
                        <option value="tls" selected=move || !starttls.get()>"TLS"</option>
                        <option value="starttls" selected=move || starttls.get()>"STARTTLS"</option>
                    </select>
                </label>
                <label>"Port" <input {..technical_text()} required inputmode="numeric" bind:value=fields.port /></label>
            </div>
            <div class="row-fields equal">
                <label>"User name" <input {..technical_text()} required autocomplete="username" bind:value=fields.username /></label>
                <PasswordField password needed=password_needed />
            </div>
            {password_needed.map(|needed| view! { <PasswordAgain needed /> })}
            <Show when=move || pop.pop3.get()>
                <PopOptionsFields pop />
            </Show>
        </fieldset>
    }
}

/// The password field: required when adding an account; when editing one (`needed` given),
/// empty keeps the stored password unless `needed` says it would go somewhere new.
#[component]
pub(crate) fn PasswordField(
    password: RwSignal<String>,
    #[prop(default = None)] needed: Option<Signal<bool>>,
) -> impl IntoView {
    let required = move || needed.is_none_or(|needed| needed.get());
    let editing = needed.is_some();
    view! {
        <label>
            "Password"
            <input required=required type="password" autocomplete="current-password"
                placeholder=move || (editing && !required()).then_some("Unchanged") bind:value=password />
        </label>
    }
}

/// Why an edit form wants the password again.
#[component]
pub(crate) fn PasswordAgain(#[prop(into)] needed: Signal<bool>) -> impl IntoView {
    view! {
        <Show when=move || needed.get()>
            <p class="hint password-again">
                <Icon icon=icondata::LuKeyRound />
                "Type the password again: it goes to the new server or user only once you do."
            </p>
        </Show>
    }
}

/// The sender and the SMTP server.
#[component]
pub(crate) fn SendingFields(fields: Fields) -> impl IntoView {
    let on_smtp_security = move |event| {
        let uses_starttls = event_target_value(&event) == "starttls";
        fields.smtp_starttls.set(uses_starttls);
        fields
            .smtp_port
            .set(default_smtp_port(uses_starttls).to_string());
    };
    let starttls = fields.smtp_starttls;
    view! {
        <fieldset class="form-section">
            <legend>"Sending (optional)"</legend>
            <div class="row-fields equal">
                <label>"Your name" <input placeholder="Ada Lovelace" bind:value=fields.display_name /></label>
                <label>"Email address" <input {..technical_text()} type="email" placeholder="me@example.org" bind:value=fields.email /></label>
            </div>
            <div class="row-fields server">
                <label>"SMTP server" <input {..technical_text()} placeholder="smtp.example.org" bind:value=fields.smtp_host /></label>
                <label>
                    "Security"
                    <select on:change=on_smtp_security>
                        <option value="starttls" selected=move || starttls.get()>"STARTTLS"</option>
                        <option value="tls" selected=move || !starttls.get()>"TLS"</option>
                    </select>
                </label>
                <label>"Port" <input {..technical_text()} inputmode="numeric" bind:value=fields.smtp_port /></label>
            </div>
            <label>
                "SMTP user name"
                <input {..technical_text()} autocomplete="off" placeholder="The same as for incoming mail" bind:value=fields.smtp_username />
            </label>
            <p class="hint">"SMTP logs in with the password above."</p>
        </fieldset>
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
    fn a_failed_login_names_the_server_and_what_to_check() {
        let text = |server, refused, reason: &str| {
            let failure = LoginFailure {
                server,
                refused,
                reason: reason.to_owned(),
            };
            login_failure_text(&failure, "The account was not added.")
        };
        let refused = text(
            LoginServer::Incoming,
            true,
            "POP3: the server refused the login",
        );
        assert!(
            refused.starts_with("The incoming mail server refused"),
            "{refused}"
        );
        let silent = text(LoginServer::Sending, false, "the login timed out after 40s");
        assert!(
            silent.starts_with("The sending server (SMTP) can't be reached"),
            "{silent}"
        );
        assert!(!silent.contains("Your changes are kept"), "{silent}");
        let other = text(LoginServer::Sending, false, "the server is closing");
        assert_eq!(
            other,
            "The login to the sending server (SMTP) failed. The server is closing. The account \
             was not added."
        );
    }

    #[test]
    fn a_new_account_takes_the_name_of_the_first_account_that_has_one() {
        let account = |sender_name: Option<&str>| AccountSummary {
            id: "Work".to_owned(),
            username: String::new(),
            host: String::new(),
            sender: None,
            sender_name: sender_name.map(str::to_owned),
            pop3: false,
            insecure_local_test: false,
            identities: Vec::new(),
            signatures: Vec::new(),
            signature_position: hermod_protocol::SignaturePosition::default(),
        };
        let accounts = [None, Some(" "), Some("Ada Lovelace"), Some("A. L.")].map(account);
        assert_eq!(own_name(&accounts), "Ada Lovelace");
        assert_eq!(own_name(&[]), "");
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
