//! The settings' edit forms of a configured account: a mail account's incoming server (with
//! its POP3 options), its sender and SMTP server; a DAV account's server, user and what it
//! syncs. As in discovery, a new server outside the address's domain is only saved once the
//! user says they trust it, and the password must be typed again before it goes to another
//! server or user. The security of a connection is TLS or STARTTLS: a connection without TLS
//! (to a local test server, set in the accounts file only) is kept while its server stays.

use crate::account_dialog::{
    Fields, FormError, IncomingFields, PasswordAgain, PasswordField, PopChoices, SendingFields,
    login_failure_text,
};
use crate::discovery::{ForeignHosts, address_domain, changed_hosts_to_confirm, url_host};
use crate::icon::Icon;
use crate::invitation_calendar::{InvitationCalendar, InvitationCalendarField};
use crate::settings::{DialogHeading, FormFooter};
use crate::state::{NoticeKind, Ui};
use crate::technical_text::technical_text;
use hermod_protocol::{
    AddedAccount, AddedDavAccount, InvitationsBy, LoginFailure, NewAccount, NewDavAccount,
    WAITING_CHANGES,
};
use leptos::prelude::*;

crate::tauri::commands! {
    /// Tries the logins of the account as edited, saving nothing; what failed.
    fn check_account_edit(account: &NewAccount) -> Option<LoginFailure>;

    fn update_account(account: &NewAccount) -> AddedAccount;

    /// `discard_waiting`: discard the waiting changes of the contacts or calendars switched
    /// off.
    fn update_dav_account(account: &NewDavAccount, discard_waiting: bool) -> AddedDavAccount;
}

/// Runs an account change; reloads the accounts, says `saved` and closes the dialog, or shows
/// the error.
pub(crate) fn run_account_change(
    ui: Ui,
    error: RwSignal<Option<String>>,
    done: impl Fn() + Copy + 'static,
    saved: String,
    change: impl std::future::Future<Output = Result<(), String>> + 'static,
) {
    leptos::task::spawn_local(async move {
        match change.await {
            Ok(()) => {
                ui.load_accounts().await;
                ui.notify(NoticeKind::Info, saved);
                done();
            }
            Err(message) => {
                let _ = error.try_set(Some(message));
            }
        }
    });
}

/// Host names compared as DNS does: without case or a trailing dot.
fn same_host(one: &str, other: &str) -> bool {
    let normal = |host: &str| host.trim().trim_end_matches('.').to_ascii_lowercase();
    normal(one) == normal(other)
}

/// Whether the typed `hosts` and `users` (incoming, SMTP; an empty SMTP user is the incoming
/// one) would send the password somewhere it never went for the account `old`: another
/// incoming server or user, or another (or a first) SMTP server or user. As the backend
/// decides it, which refuses such an edit without the password.
fn password_goes_elsewhere(old: &NewAccount, hosts: &[String; 2], users: &[String; 2]) -> bool {
    let smtp_user = |smtp: &str, incoming: &str| {
        let smtp = smtp.trim();
        if smtp.is_empty() {
            incoming.trim().to_owned()
        } else {
            smtp.to_owned()
        }
    };
    let incoming = !same_host(&old.host, &hosts[0]) || old.username.trim() != users[0].trim();
    let smtp = !hosts[1].trim().is_empty()
        && (!same_host(&old.smtp_host, &hosts[1])
            || smtp_user(&old.smtp_username, &old.username) != smtp_user(&users[1], &users[0]));
    incoming || smtp
}

/// The trust confirmation of an edit form: cleared whenever the hosts to confirm change.
fn confirmation(foreign: Memo<Vec<String>>) -> RwSignal<bool> {
    let trusted = RwSignal::new(false);
    Effect::new(move |previous: Option<()>| {
        foreign.with(|_| ());
        if previous.is_some() {
            trusted.set(false);
        }
    });
    trusted
}

/// Tries the logins of the edited account; one that fails is the error, and `failed` keeps the
/// account, which can be saved all the same.
async fn check_edit(
    account: &NewAccount,
    failed: RwSignal<Option<NewAccount>>,
) -> Result<(), String> {
    let checked = check_account_edit(account).await?;
    // Closed while it was checked: that called the change off.
    if failed.try_get_untracked().is_none() {
        return Err("the form was closed".to_owned());
    }
    let Some(failure) = checked else {
        return Ok(());
    };
    failed.set(Some(account.clone()));
    Err(login_failure_text(&failure, "The changes were not saved."))
}

/// Saves the edited account (its logins tried first, unless `unchecked`), then its calendar for
/// invitations.
async fn save_edit(
    account: &NewAccount,
    unchecked: bool,
    failed: RwSignal<Option<NewAccount>>,
    save_calendar: impl Future<Output = Result<(), String>>,
) -> Result<(), String> {
    if !unchecked {
        check_edit(account, failed).await?;
    }
    update_account(account).await?;
    save_calendar.await
}

/// Whether the form still holds the account whose login `failed`: after an edit, the login is
/// tried again first.
fn may_skip_check(
    fields: Fields,
    pop: PopChoices,
    password: RwSignal<String>,
    failed: RwSignal<Option<NewAccount>>,
) -> Memo<bool> {
    Memo::new(move |_| {
        fields.track();
        pop.track();
        password.track();
        failed.with(|failed| {
            failed.is_some() && *failed == fields.account(pop, password.get_untracked()).ok()
        })
    })
}

/// Whether the accounts file lets the account `id` reach a local test server without TLS.
fn is_insecure_local_test(ui: Ui, id: &str) -> bool {
    ui.accounts.with_untracked(|accounts| {
        accounts
            .iter()
            .any(|account| account.id == id && account.insecure_local_test)
    })
}

#[component]
pub(crate) fn EditAccount(
    form: NewAccount,
    done: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let error = RwSignal::new(None::<String>);
    let fields = Fields::of(&form);
    let pop = PopChoices::of(form.pop3);
    let password = RwSignal::new(String::new());
    let original = StoredValue::new(form.clone());
    let domain = address_domain(&form.email);
    let old_hosts = [form.host.clone(), form.smtp_host.clone()];
    let foreign =
        Memo::new(move |_| changed_hosts_to_confirm(&old_hosts, &fields.hosts(), &domain));
    let trusted = confirmation(foreign);
    let invitations = InvitationCalendar::new();
    // The account whose login failed last: it can be saved all the same, as it was checked.
    let failed = RwSignal::new(None::<NewAccount>);
    let busy = RwSignal::new(false);
    let needed = Signal::derive(move || {
        original
            .with_value(|old| password_goes_elsewhere(old, &fields.hosts(), &fields.usernames()))
    });
    let insecure = is_insecure_local_test(ui, &form.id);
    let blocked =
        Signal::derive(move || busy.get() || (!foreign.with(Vec::is_empty) && !trusted.get()));
    let may_skip_check = may_skip_check(fields, pop, password, failed);
    let save = move |unchecked: bool| {
        error.set(None);
        failed.set(None);
        let account = match fields.account(pop, password.get_untracked()) {
            Ok(account) => account,
            Err(message) => {
                error.set(Some(message));
                return;
            }
        };
        let save_calendar = invitations.save(original.with_value(|old| old.id.clone()));
        busy.set(true);
        run_account_change(ui, error, done, "Account saved".to_owned(), async move {
            let saved = save_edit(&account, unchecked, failed, save_calendar).await;
            let _ = busy.try_set(false);
            saved
        });
    };
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        save(false);
    };
    view! {
        <form class="dialog-body form account-form" on:submit=submit>
            <DialogHeading icon=icondata::LuUserPen title=format!("Edit {}", form.id)
                text="Changes apply at once: Hermod reconnects with them. A new server or user name syncs the account anew; its drafts and outgoing mail stay." />
            {insecure.then(|| view! { <PlainTestNote /> })}
            <Show when=move || !foreign.with(Vec::is_empty)>
                <ForeignHosts hosts=Signal::from(foreign) trusted />
            </Show>
            <IncomingFields fields pop password password_needed=needed />
            <SendingFields fields />
            <InvitationCalendarField account=form.id.clone() state=invitations />
            <FormError error />
            <SaveActions busy blocked may_skip_check save_unchecked=move || save(true) done />
        </form>
    }
}

/// Cancel and Save, and after a failed login Save without checking it.
#[component]
fn SaveActions(
    busy: RwSignal<bool>,
    blocked: Signal<bool>,
    may_skip_check: Memo<bool>,
    save_unchecked: impl Fn() + Copy + Send + Sync + 'static,
    done: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    view! {
        <div class="dialog-actions">
            <button type="button" on:click=move |_| done()>"Cancel"</button>
            <Show when=move || may_skip_check.get()>
                <button type="button" disabled=move || blocked.get() on:click=move |_| save_unchecked()>
                    "Save without checking"
                </button>
            </Show>
            <button type="submit" class="primary" disabled=move || blocked.get()>
                {move || if busy.get() { "Saving…" } else { "Save" }}
            </button>
        </div>
    }
}

/// Why a server's security looks as it does for a local test account.
#[component]
fn PlainTestNote() -> impl IntoView {
    view! {
        <div class="found-banner">
            <Icon icon=icondata::LuShieldOff />
            <div>
                <strong>"Insecure local test connection"</strong>
                <p>"The accounts file connects this account without TLS to a test server on this computer. Hermod keeps that while the server stays the same; another server must use TLS."</p>
            </div>
        </div>
    }
}

#[component]
pub(crate) fn EditDavAccount(
    form: NewDavAccount,
    /// The accounts file lets it reach a local test server without TLS.
    insecure: bool,
    /// Whether its server sends invitations itself; None: not known yet.
    server_schedules: Option<bool>,
    done: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let error = RwSignal::new(None::<String>);
    let original = StoredValue::new(form.clone());
    let url = RwSignal::new(form.url.clone());
    let username = RwSignal::new(form.username.clone());
    let password = RwSignal::new(String::new());
    let contacts = RwSignal::new(form.contacts);
    let calendars = RwSignal::new(form.calendars);
    let invitations_by = RwSignal::new(form.invitations_by);
    let old_host = [url_host(&form.url)];
    let foreign =
        Memo::new(move |_| changed_hosts_to_confirm(&old_host, &[url_host(&url.get())], ""));
    let trusted = confirmation(foreign);
    let needed = password_needed(original, url, username);
    let blocked = Signal::derive(move || !foreign.with(Vec::is_empty) && !trusted.get());
    let sends_nothing = sends_nothing(original, url, invitations_by, server_schedules);
    let save = move |discard_waiting: bool| {
        let account = NewDavAccount {
            url: url.get_untracked(),
            username: username.get_untracked(),
            password: password.get_untracked(),
            contacts: contacts.get_untracked(),
            calendars: calendars.get_untracked(),
            invitations_by: offered(&url.get_untracked(), invitations_by.get_untracked()),
            ..original.get_value()
        };
        let change = update_dav(ui, account, discard_waiting);
        run_account_change(ui, error, done, "Account saved".to_owned(), change);
    };
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        save(false);
    };
    view! {
        <form class="dialog-body form" on:submit=submit>
            <DialogHeading icon=icondata::LuCalendarCog title=format!("Edit {}", form.id) text="Changes apply at once. Address books or calendars switched off are removed from this computer." />
            {insecure.then(|| view! { <PlainTestNote /> })}
            <Show when=move || !foreign.with(Vec::is_empty)>
                <ForeignHosts hosts=Signal::from(foreign) trusted />
            </Show>
            <label>"Server URL" <input {..technical_text()} required inputmode="url" bind:value=url /></label>
            <div class="row-fields equal">
                <label>"User name" <input {..technical_text()} required autocomplete="username" bind:value=username /></label>
                <PasswordField password needed=Some(needed) />
            </div>
            <PasswordAgain needed />
            <label class="check"><input type="checkbox" bind:checked=contacts />"Sync address books"</label>
            <label class="check"><input type="checkbox" bind:checked=calendars />"Sync calendars"</label>
            <InvitationsChoice invitations_by google=Signal::derive(move || is_google(&url.get())) sends_nothing />
            <DiscardOffer
                error
                blocked
                fields=Signal::derive(move || (url.get(), username.get(), contacts.get(), calendars.get()))
                discard=Callback::new(move |()| save(true))
            />
            <FormFooter error done action="Save" disabled=blocked />
        </form>
    }
}

/// Whether the choice leaves invitations to a server known not to send them; of another server
/// than the `original` one nothing is known.
fn sends_nothing(
    original: StoredValue<NewDavAccount>,
    url: RwSignal<String>,
    invitations_by: RwSignal<InvitationsBy>,
    server_schedules: Option<bool>,
) -> Signal<bool> {
    Signal::derive(move || {
        let same_server = original.with_value(|old| url_host(&old.url) == url_host(&url.get()));
        nobody_sends(
            invitations_by.get(),
            server_schedules.filter(|_| same_server),
        )
    })
}

/// Whether the password must be typed again: the form goes to another server or user than
/// the `original` one.
fn password_needed(
    original: StoredValue<NewDavAccount>,
    url: RwSignal<String>,
    username: RwSignal<String>,
) -> Signal<bool> {
    Signal::derive(move || {
        original.with_value(|old| {
            url_host(&old.url) != url_host(&url.get())
                || old.username.trim() != username.get().trim()
        })
    })
}

/// The choices of who sends invitations and answers: the value in the form, and its label.
const INVITATIONS_BY: [(InvitationsBy, &str, &str); 3] = [
    (InvitationsBy::Automatic, "automatic", "Automatic"),
    (InvitationsBy::Hermod, "hermod", "Hermod, by mail"),
    (InvitationsBy::Server, "server", "Calendar server"),
];

/// Who sends the invitations, updates and cancellations of the user's events and the answers
/// to invitations, for this account's calendars.
#[component]
fn InvitationsChoice(
    invitations_by: RwSignal<InvitationsBy>,
    google: Signal<bool>,
    /// The choice leaves invitations to a server that sends none.
    sends_nothing: Signal<bool>,
) -> impl IntoView {
    let shown = move || match invitations_by.get() {
        InvitationsBy::Hermod if google.get() => InvitationsBy::Automatic,
        choice => choice,
    };
    let change = move |event: leptos::ev::Event| {
        let value = event_target_value(&event);
        if let Some((choice, _, _)) = INVITATIONS_BY.iter().find(|(_, key, _)| *key == value) {
            invitations_by.set(*choice);
        }
    };
    view! {
        <label>"Invitations and replies sent by"
            <select on:change=change>
                {INVITATIONS_BY.map(|(choice, key, label)| view! {
                    <option
                        value=key
                        selected=move || shown() == choice
                        disabled=move || google.get() && choice == InvitationsBy::Hermod
                    >{label}</option>
                }).collect_view()}
            </select>
        </label>
        <Show when=move || sends_nothing.get()>
            <div class="found-banner blocked" role="alert">
                <Icon icon=icondata::LuTriangleAlert />
                <p>"This server does not send invitations or replies, so nobody would get any. Choose Automatic to have Hermod mail them."</p>
            </div>
        </Show>
        <Show when=move || google.get()>
            <p class="hint">"Google always sends the invitations and replies of its calendars itself, as the calendar's owner, and ignores a request to leave them to Hermod; so Hermod does not send them by mail here."</p>
        </Show>
        <p class="hint">"Automatic: your calendar server if it sends them itself for your address (Google, Nextcloud, iCloud, Fastmail), else Hermod by mail. A change applies to new events and new replies; events Hermod already sent invitations or replies for stay with Hermod."</p>
    }
}

/// Whether the server at `url` is Google's, which always sends invitations and replies itself.
fn is_google(url: &str) -> bool {
    let host = url_host(url);
    ["google.com", "googleusercontent.com"]
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
}

/// Whether `choice` leaves invitations and replies to a server known not to send them.
fn nobody_sends(choice: InvitationsBy, server_schedules: Option<bool>) -> bool {
    choice == InvitationsBy::Server && server_schedules == Some(false)
}

/// What is saved of `choice` for the server at `url`: never Hermod for Google.
fn offered(url: &str, choice: InvitationsBy) -> InvitationsBy {
    match choice {
        InvitationsBy::Hermod if is_google(url) => InvitationsBy::Automatic,
        choice => choice,
    }
}

/// Saves the DAV account's settings (see [`update_dav_account`]), then reads the calendars
/// again.
async fn update_dav(ui: Ui, account: NewDavAccount, discard_waiting: bool) -> Result<(), String> {
    let saved = update_dav_account(&account, discard_waiting)
        .await
        .map(drop);
    ui.load_calendars().await;
    saved
}

/// The fields of the DAV account form a refusal is about: URL, user, address books, calendars.
type DavFields = (String, String, bool, bool);

/// Whether the error refuses switching off contacts or calendars whose changes still wait.
fn offers_discard(error: Option<&str>) -> bool {
    error.is_some_and(|message| message.contains(WAITING_CHANGES))
}

/// After a refusal to switch off contacts or calendars whose changes still wait for the
/// server: the way out, losing those changes. It is about the form as it was refused: a
/// change of its `fields` takes the error (and the offer) away, and it waits for a new host
/// to be confirmed (`blocked`) like Save.
#[component]
fn DiscardOffer(
    error: RwSignal<Option<String>>,
    blocked: Signal<bool>,
    fields: Signal<DavFields>,
    discard: Callback<()>,
) -> impl IntoView {
    let sending = RwSignal::new(false);
    Effect::new(move |previous: Option<()>| {
        fields.track();
        if previous.is_some() {
            error.set(None);
        }
    });
    // A new answer (or none) ends the discard that was sent.
    Effect::new(move |_| {
        error.track();
        sending.set(false);
    });
    let refused = move || error.with(|error| offers_discard(error.as_deref()));
    let click = move |_| {
        if sending.get_untracked() || blocked.get_untracked() {
            return;
        }
        sending.set(true);
        discard.run(());
    };
    view! {
        <Show when=refused>
            <div class="discard-offer" role="group" aria-label="Discard the waiting changes">
                <p>"You can switch off now and discard those changes. They are lost: the server never gets them. If one of them is a contact or event you moved to another account, it stays in this account on the server too."</p>
                <button type="button" class="danger-button" disabled=move || blocked.get() || sending.get() on:click=click>"Switch off and discard the waiting changes"</button>
            </div>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_is_never_left_to_hermod() {
        let google = "https://apidata.googleusercontent.com/caldav/v2/";
        assert!(is_google(google));
        assert!(is_google("calendar.google.com"));
        assert!(!is_google("https://notgoogle.com/dav"));
        assert_eq!(
            offered(google, InvitationsBy::Hermod),
            InvitationsBy::Automatic
        );
        assert_eq!(
            offered("https://cloud.example.org", InvitationsBy::Hermod),
            InvitationsBy::Hermod
        );
    }

    #[test]
    fn a_server_known_not_to_send_invitations_is_warned_about() {
        assert!(nobody_sends(InvitationsBy::Server, Some(false)));
        assert!(!nobody_sends(InvitationsBy::Server, Some(true)));
        assert!(!nobody_sends(InvitationsBy::Server, None));
        assert!(!nobody_sends(InvitationsBy::Automatic, Some(false)));
    }

    #[test]
    fn only_a_refusal_for_waiting_changes_offers_to_discard_them() {
        let refused = format!(
            "An address book of cloud {WAITING_CHANGES}. Hermod switches it off once they are sent."
        );
        assert!(offers_discard(Some(&refused)));
        assert!(!offers_discard(Some("The server could not be reached")));
        assert!(!offers_discard(None));
    }

    fn configured() -> NewAccount {
        NewAccount {
            id: "work".to_owned(),
            host: "imap.example.org".to_owned(),
            port: 993,
            starttls: false,
            pop3: None,
            username: "me".to_owned(),
            password: String::new(),
            email: "me@example.org".to_owned(),
            display_name: String::new(),
            smtp_host: "smtp.example.org".to_owned(),
            smtp_port: 465,
            smtp_starttls: false,
            smtp_username: String::new(),
        }
    }

    fn typed(incoming: &str, smtp: &str) -> [String; 2] {
        [incoming.to_owned(), smtp.to_owned()]
    }

    #[test]
    fn the_password_is_asked_for_before_it_goes_to_another_server_or_user() {
        let old = configured();
        let hosts = typed("imap.example.org", "smtp.example.org");
        let users = typed("me", "");
        assert!(!password_goes_elsewhere(&old, &hosts, &users));
        // Case and a trailing dot are the same host; the SMTP user spelled out is the same.
        let same = typed("IMAP.example.org.", "smtp.example.org");
        assert!(!password_goes_elsewhere(&old, &same, &typed("me", "me")));
        for (hosts, users) in [
            (
                typed("imap.other.example", "smtp.example.org"),
                typed("me", ""),
            ),
            (
                typed("imap.example.org", "smtp.other.example"),
                typed("me", ""),
            ),
            (
                typed("imap.example.org", "smtp.example.org"),
                typed("you", ""),
            ),
            (
                typed("imap.example.org", "smtp.example.org"),
                typed("me", "submit"),
            ),
        ] {
            assert!(
                password_goes_elsewhere(&old, &hosts, &users),
                "{hosts:?} {users:?}"
            );
        }
        // No SMTP server at all sends the password nowhere new.
        assert!(!password_goes_elsewhere(
            &old,
            &typed("imap.example.org", " "),
            &users
        ));
        // A first SMTP server for a reading-only account does.
        let reading = NewAccount {
            smtp_host: String::new(),
            ..configured()
        };
        assert!(password_goes_elsewhere(&reading, &hosts, &users));
    }
}
