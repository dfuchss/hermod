//! The email-first step of the add-account dialog: the address, then "Find settings" with the
//! steps as the backend tries them (cancellable), then the account form filled in with what
//! was found and where it came from. Nothing is saved or logged in to before the user
//! confirms the form; a server outside the address's domain must be confirmed explicitly.

use crate::state::Ui;
use crate::technical_text::technical_text;
use hermod_protocol::{
    Discovery, DiscoveryStep, FoundSettings, MailProtocol, SettingsSource, SignIn, StepOutcome,
};
use leptos::prelude::*;
use leptos_icons::Icon;
use std::cell::Cell;

thread_local! {
    /// The number of the last search started, so late answers of older ones are ignored.
    static LAST_REQUEST: Cell<u64> = const { Cell::new(0) };
}

fn next_request() -> u64 {
    LAST_REQUEST.with(|last| {
        let next = last.get() + 1;
        last.set(next);
        next
    })
}

crate::tauri::commands! {
    fn discover_settings(request: u64, address: &str) -> Discovery;

    fn cancel_discovery(request: u64) -> ();
}

/// The values the account form starts with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Prefill {
    pub id: String,
    pub host: String,
    pub port: u16,
    pub starttls: bool,
    pub pop3: bool,
    pub username: String,
    pub email: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_starttls: bool,
}

impl Default for Prefill {
    fn default() -> Self {
        Self {
            id: String::new(),
            host: String::new(),
            port: 993,
            starttls: false,
            pop3: false,
            username: String::new(),
            email: String::new(),
            smtp_host: String::new(),
            smtp_port: 587,
            smtp_starttls: true,
        }
    }
}

impl Prefill {
    /// For typing everything in: just the address (as account name, sender and user name).
    pub(crate) fn manual(address: &str) -> Self {
        let address = address.trim();
        Self {
            id: address.to_owned(),
            username: address.to_owned(),
            email: address.to_owned(),
            ..Self::default()
        }
    }

    /// From a search: the found servers, else just the address.
    pub(crate) fn found(discovery: &Discovery) -> Self {
        let mut prefill = Self::manual(&discovery.address);
        let Some(settings) = &discovery.settings else {
            return prefill;
        };
        if let Some(incoming) = &settings.incoming {
            prefill.host.clone_from(&incoming.host);
            prefill.port = incoming.port;
            prefill.starttls = incoming.starttls;
            prefill.pop3 = incoming.protocol == MailProtocol::Pop3;
            if !incoming.username.is_empty() {
                prefill.username.clone_from(&incoming.username);
            }
        }
        if let Some(smtp) = &settings.smtp {
            prefill.smtp_host.clone_from(&smtp.host);
            prefill.smtp_port = smtp.port;
            prefill.smtp_starttls = smtp.starttls;
        }
        prefill
    }
}

/// What a step does, while it runs.
pub(crate) fn step_text(step: &DiscoveryStep) -> String {
    match step {
        DiscoveryStep::Domain(domain) => format!("Checking {domain}…"),
        DiscoveryStep::Dns(domain) => format!("Looking up the DNS records of {domain}…"),
        DiscoveryStep::ProviderDatabase(domain) => {
            format!("Looking up {domain} in Thunderbird's database…")
        }
        DiscoveryStep::Guess(domain) => {
            format!("Trying common server names and mail servers of {domain}…")
        }
    }
}

/// Where found settings came from, for the chip above the form.
pub(crate) fn source_text(source: &SettingsSource) -> String {
    match source {
        SettingsSource::Domain(domain) => format!("From {domain}"),
        SettingsSource::Dns => "From DNS".to_owned(),
        SettingsSource::ProviderDatabase(_) => "From Thunderbird's database".to_owned(),
        SettingsSource::Guess => "Guessed — please check".to_owned(),
    }
}

fn source_icon(source: &SettingsSource) -> icondata::Icon {
    match source {
        SettingsSource::Domain(_) => icondata::LuGlobe,
        SettingsSource::Dns => icondata::LuNetwork,
        SettingsSource::ProviderDatabase(_) => icondata::LuDatabase,
        SettingsSource::Guess => icondata::LuWandSparkles,
    }
}

/// Whether the form may be saved with these settings: never for an `OAuth2`-only provider,
/// and only once the `foreign` hosts (see [`hosts_to_confirm`]) are confirmed.
pub(crate) fn may_save(
    settings: Option<&FoundSettings>,
    foreign: &[String],
    trusted: bool,
) -> bool {
    settings.is_none_or(|settings| {
        settings.sign_in != SignIn::OAuthOnly && (foreign.is_empty() || trusted)
    })
}

/// Whether the foreign `hosts` are warned about: only while the account can be saved at all.
fn warns_about_hosts(sign_in: SignIn, hosts: &[String]) -> bool {
    sign_in != SignIn::OAuthOnly && !hosts.is_empty()
}

/// Whether `host` is one of Google's mail servers.
fn google_host(host: &str) -> bool {
    let host = normalized(host);
    inside(&host, "gmail.com") || inside(&host, "googlemail.com")
}

/// `host` without spaces around it or a trailing dot, in lower case.
fn normalized(host: &str) -> String {
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// The domain of `address`, as [`normalized`].
pub(crate) fn address_domain(address: &str) -> String {
    address
        .rsplit_once('@')
        .map_or_else(String::new, |(_, domain)| normalized(domain))
}

/// Whether `host` is `domain` or a name below it (both [`normalized`]).
fn inside(host: &str, domain: &str) -> bool {
    !domain.is_empty()
        && (host == domain
            || host
                .strip_suffix(domain)
                .is_some_and(|below| below.ends_with('.')))
}

/// The servers to confirm before saving, as the form is now (`form`: its incoming and SMTP
/// hosts): each one the search flagged, and each one the user typed instead that lies outside
/// the address's `domain`; then a flagged contacts and calendars server (not in the form).
pub(crate) fn hosts_to_confirm(
    settings: &FoundSettings,
    domain: &str,
    form: &[String],
) -> Vec<String> {
    let found: Vec<String> = [&settings.incoming, &settings.smtp]
        .into_iter()
        .flatten()
        .map(|server| normalized(&server.host))
        .collect();
    let flagged: Vec<String> = settings
        .foreign_hosts
        .iter()
        .map(|host| normalized(host))
        .collect();
    let mut confirm: Vec<String> = Vec::new();
    for host in form.iter().map(|host| normalized(host)) {
        let foreign = flagged.contains(&host) || (!found.contains(&host) && !inside(&host, domain));
        if !host.is_empty() && foreign && !confirm.contains(&host) {
            confirm.push(host);
        }
    }
    for host in flagged {
        if !found.contains(&host) && !confirm.contains(&host) {
            confirm.push(host);
        }
    }
    confirm
}

/// The servers to confirm before an edit of a configured account is saved: each `typed` host
/// that is none of the account's `old` hosts and lies outside the sender address's `domain`
/// (empty: every new host). The password goes to them, so a server someone talked the user
/// into gets the same warning as in discovery.
pub(crate) fn changed_hosts_to_confirm(
    old: &[String],
    typed: &[String],
    domain: &str,
) -> Vec<String> {
    let old: Vec<String> = old.iter().map(|host| normalized(host)).collect();
    let mut confirm: Vec<String> = Vec::new();
    for host in typed.iter().map(|host| normalized(host)) {
        if !host.is_empty()
            && !old.contains(&host)
            && !inside(&host, domain)
            && !confirm.contains(&host)
        {
            confirm.push(host);
        }
    }
    confirm
}

/// The host of a URL as typed (`https://user@host:8443/path`), [`normalized`]; a URL
/// without a scheme is a host and maybe a path.
pub(crate) fn url_host(url: &str) -> String {
    let rest = url.trim();
    let rest = rest.split_once("://").map_or(rest, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    };
    normalized(host)
}

/// A search for settings as the address step runs it.
#[derive(Clone, Copy)]
struct Search {
    /// The request number of the running search.
    running: RwSignal<Option<u64>>,
    /// The steps it started so far.
    steps: RwSignal<Vec<DiscoveryStep>>,
    error: RwSignal<Option<String>>,
}

impl Search {
    /// A search that follows the backend's progress events.
    fn new(ui: Ui) -> Self {
        let search = Self {
            running: RwSignal::new(None),
            steps: RwSignal::new(Vec::new()),
            error: RwSignal::new(None),
        };
        Effect::new(move |_| {
            let Some(progress) = ui.discovery_progress().get() else {
                return;
            };
            if search.running.get_untracked() == Some(progress.request) {
                search.steps.update(|steps| {
                    if !steps.contains(&progress.step) {
                        steps.push(progress.step);
                    }
                });
            }
        });
        search
    }

    fn is_running(self) -> bool {
        self.running.get().is_some()
    }

    /// Searches settings for `address`; `done` gets them unless the search was stopped.
    fn start(self, address: String, done: Callback<Option<Discovery>>) {
        if self.running.get_untracked().is_some() {
            return;
        }
        let request = next_request();
        self.running.set(Some(request));
        self.steps.set(Vec::new());
        self.error.set(None);
        leptos::task::spawn_local(async move {
            let result = discover_settings(request, &address).await;
            if !self.answers(request) {
                return;
            }
            self.running.set(None);
            match result {
                Ok(discovery) => done.run(Some(discovery)),
                Err(message) => self.error.set(Some(message)),
            }
        });
    }

    /// Whether an answer to `request` is still wanted: it was not stopped or replaced, and the
    /// step is still shown (Escape, closing the dialog or typing the settings in drop it, and
    /// its signals with it).
    fn answers(self, request: u64) -> bool {
        self.running.try_get_untracked().flatten() == Some(request)
    }

    /// Stops the running search, if any.
    fn stop(self) {
        if let Some(request) = self.running.try_get_untracked().flatten() {
            let _ = self.running.try_set(None);
            leptos::task::spawn_local(async move {
                let _ = cancel_discovery(request).await;
            });
        }
    }
}

/// The address and the search. `done` gets the search's result, or None for typing the
/// settings in.
#[component]
pub(crate) fn EmailStep(
    address: RwSignal<String>,
    #[prop(into)] done: Callback<Option<Discovery>>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let search = Search::new(ui);
    on_cleanup(move || search.stop());
    // `autofocus` only counts for what a modal shows as it opens; this step is also shown
    // again ("Change address"), and the focus comes back here when a search ends without an
    // answer (Stop, an error), as the Stop button it was on is gone.
    let input = NodeRef::<leptos::html::Input>::new();
    input.on_load(|input| {
        let _ = input.focus();
    });
    Effect::new(move |was_running: Option<bool>| {
        let running = search.is_running();
        if was_running == Some(true)
            && !running
            && let Some(input) = input.get_untracked()
        {
            let _ = input.focus();
        }
        running
    });
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        search.start(address.get_untracked(), done);
    };
    view! {
        <form class="email-step" on:submit=submit aria-busy=move || search.is_running().to_string()>
            <label>
                "Email address"
                <input
                    {..technical_text()}
                    type="email"
                    required
                    autofocus
                    node_ref=input
                    autocomplete="email"
                    placeholder="you@example.org"
                    readonly=move || search.is_running()
                    bind:value=address
                />
            </label>
            <Show
                when=move || search.is_running()
                fallback=move || view! { <LookupNote error=search.error /> }
            >
                <SearchSteps steps=search.steps />
            </Show>
            <EmailActions search done />
        </form>
    }
}

/// Typing the settings in instead; Cancel and Find settings, or Stop while searching.
#[component]
fn EmailActions(search: Search, done: Callback<Option<Discovery>>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    // Swapped in for "Find settings", which had the focus: Escape and Enter keep working.
    let stop_button = move || {
        let stop = NodeRef::<leptos::html::Button>::new();
        stop.on_load(|stop| {
            let _ = stop.focus();
        });
        view! { <button type="button" node_ref=stop on:click=move |_| search.stop()>"Stop"</button> }
    };
    view! {
        <div class="dialog-actions">
            <button
                type="button"
                class="link-button manual-entry"
                on:click=move |_| {
                    search.stop();
                    done.run(None);
                }
            >
                "Enter settings manually"
            </button>
            <Show
                when=move || search.is_running()
                fallback=move || view! {
                    <button type="button" on:click=move |_| ui.adding_account().set(false)>"Cancel"</button>
                    <button type="submit" class="primary">
                        <Icon icon=icondata::LuSearch />
                        "Find settings"
                    </button>
                }
            >
                {stop_button()}
            </Show>
        </div>
    }
}

/// Before a search: what will be asked where (or why the last search failed).
#[component]
fn LookupNote(error: RwSignal<Option<String>>) -> impl IntoView {
    move || {
        match error.get() {
        Some(message) => view! {
            <p class="form-error" role="alert">
                <Icon icon=icondata::LuCircleAlert />
                {message}
            </p>
        }
        .into_any(),
        None => view! {
            <p class="hint lookup-note">
                "Hermod asks your mail domain for its settings, then DNS. If that finds nothing, it \
                 looks the domain (never your address) up in Thunderbird's provider database at \
                 Mozilla; Settings → Accounts turns that off."
            </p>
        }
        .into_any(),
    }
    }
}

/// The steps of the running search: done ones, then the current one with a spinner.
#[component]
fn SearchSteps(steps: RwSignal<Vec<DiscoveryStep>>) -> impl IntoView {
    let rows = move || {
        let steps = steps.get();
        let last = steps.len().saturating_sub(1);
        steps
            .into_iter()
            .enumerate()
            .map(|(index, step)| {
                let current = index == last;
                view! {
                    <li class:current=current class:database=matches!(step, DiscoveryStep::ProviderDatabase(_))>
                        <span class="step-icon" class:spinning=current aria-hidden="true">
                            {if current {
                                view! { <Icon icon=icondata::LuLoaderCircle /> }
                            } else {
                                view! { <Icon icon=icondata::LuCircleMinus /> }
                            }}
                        </span>
                        {step_text(&step)}
                    </li>
                }
            })
            .collect_view()
    };
    view! {
        <ol class="search-steps" role="status" aria-live="polite">
            <Show when=move || steps.with(Vec::is_empty)>
                <li class="current">
                    <span class="step-icon spinning" aria-hidden="true"><Icon icon=icondata::LuLoaderCircle /></span>
                    "Starting…"
                </li>
            </Show>
            {rows}
        </ol>
    }
}

/// Above the form: where the settings came from, what to check, and what was tried.
#[component]
pub(crate) fn FoundSummary(
    discovery: Discovery,
    #[prop(into)] foreign: Signal<Vec<String>>,
    trusted: RwSignal<bool>,
) -> impl IntoView {
    let domain = address_domain(&discovery.address);
    let attempts = discovery.attempts.clone();
    let body = match discovery.settings {
        None => view! {
            <div class="found-banner missing">
                <Icon icon=icondata::LuInfo />
                <div>
                    <strong>{format!("No settings found for {domain}")}</strong>
                    <p>"Enter them below; your provider's help pages list them."</p>
                </div>
            </div>
        }
        .into_any(),
        Some(settings) => view! { <FoundNotes settings foreign trusted /> }.into_any(),
    };
    view! {
        <div class="found-summary">
            {body}
            <Attempts attempts />
        </div>
    }
}

#[component]
fn FoundNotes(
    settings: FoundSettings,
    foreign: Signal<Vec<String>>,
    trusted: RwSignal<bool>,
) -> impl IntoView {
    let guessed = settings.source == SettingsSource::Guess;
    let provider = settings
        .provider
        .clone()
        .unwrap_or_else(|| "This provider".to_owned());
    let gmail = settings
        .incoming
        .as_ref()
        .is_some_and(|server| google_host(&server.host));
    let sign_in = settings.sign_in;
    let warn = move || foreign.with(|hosts| warns_about_hosts(sign_in, hosts));
    view! {
        <div class="found-chip" class:guessed=move || guessed || warn()>
            <Icon icon=source_icon(&settings.source) />
            {source_text(&settings.source)}
        </div>
        {guessed.then(|| view! {
            <p class="hint">"These servers answered, but nobody confirmed they are yours. Check them with your provider before you continue."</p>
        })}
        <SignInNote sign_in=settings.sign_in provider gmail />
        <Show when=warn>
            <ForeignHosts hosts=foreign trusted />
        </Show>
    }
}

/// What the provider's sign-in means for Hermod (which has no `OAuth2` yet).
#[component]
fn SignInNote(sign_in: SignIn, provider: String, gmail: bool) -> impl IntoView {
    match sign_in {
        SignIn::Password => ().into_any(),
        SignIn::AppPassword => view! {
            <div class="found-banner">
                <Icon icon=icondata::LuKeyRound />
                <div>
                    <strong>"Use an app password"</strong>
                    <p>
                        {format!("{provider} prefers a sign-in through its website (OAuth2), which Hermod can't do yet, but it also takes an app password. ")}
                        {if gmail {
                            "In your Google account, turn on 2-step verification and create an app password under Security."
                        } else {
                            "Create one in your account's security settings and enter it below."
                        }}
                    </p>
                </div>
            </div>
        }
        .into_any(),
        SignIn::OAuthOnly => view! {
            <div class="found-banner blocked" role="alert">
                <Icon icon=icondata::LuShieldX />
                <div>
                    <strong>{format!("Hermod can't sign in to {provider} yet")}</strong>
                    <p>"It allows sign-in through its website (OAuth2) only, which Hermod doesn't support yet."</p>
                </div>
            </div>
        }
        .into_any(),
    }
}

/// Servers outside the address's domain: shown before anything is saved, with a confirmation
/// (which the form clears whenever the list changes).
#[component]
pub(crate) fn ForeignHosts(hosts: Signal<Vec<String>>, trusted: RwSignal<bool>) -> impl IntoView {
    let list = move || hosts.with(|hosts| hosts.join(", "));
    view! {
        <div class="found-banner foreign" role="alert">
            <Icon icon=icondata::LuTriangleAlert />
            <div>
                <strong>{move || format!("Your mail would go to {}", list())}</strong>
                <p>"Nothing shows this server belongs to your address's domain or its mail provider. Your password goes there when you add the account; continue only if your provider told you to use it."</p>
                <label class="check-row">
                    <input type="checkbox" bind:checked=trusted />
                    {move || format!("I trust {}", list())}
                </label>
            </div>
        </div>
    }
}

/// What the search tried, folded away.
#[component]
fn Attempts(attempts: Vec<hermod_protocol::Attempt>) -> impl IntoView {
    let rows = attempts
        .into_iter()
        .map(|attempt| {
            let (icon, class, outcome) = match attempt.outcome {
                StepOutcome::Found => (icondata::LuCircleCheck, "found", "found".to_owned()),
                StepOutcome::NotFound => (icondata::LuCircleMinus, "none", "nothing".to_owned()),
                StepOutcome::Failed(reason) => (icondata::LuCircleX, "failed", reason),
            };
            let label = step_text(&attempt.step);
            let label = label.trim_end_matches('…').to_owned();
            view! {
                <li class=class>
                    <Icon icon=icon />
                    <span>{label}</span>
                    <span class="attempt-outcome">{outcome}</span>
                </li>
            }
        })
        .collect_view();
    view! {
        <details class="attempts">
            <summary>"What Hermod tried"</summary>
            <ul>{rows}</ul>
        </details>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_protocol::FoundServer;

    fn server(protocol: MailProtocol, host: &str, port: u16, starttls: bool) -> FoundServer {
        FoundServer {
            protocol,
            host: host.to_owned(),
            port,
            starttls,
            username: "ada".to_owned(),
        }
    }

    fn found(settings: Option<FoundSettings>) -> Discovery {
        Discovery {
            address: "ada@example.org".to_owned(),
            settings,
            attempts: Vec::new(),
        }
    }

    fn settings() -> FoundSettings {
        FoundSettings {
            source: SettingsSource::Dns,
            provider: None,
            incoming: Some(server(MailProtocol::Pop3, "pop.example.org", 995, false)),
            smtp: Some(server(MailProtocol::Smtp, "smtp.example.org", 465, false)),
            sign_in: SignIn::Password,
            foreign_hosts: Vec::new(),
            dav: None,
        }
    }

    #[test]
    fn found_settings_fill_the_form() {
        let prefill = Prefill::found(&found(Some(settings())));
        assert_eq!(prefill.id, "ada@example.org");
        assert_eq!(
            (prefill.host.as_str(), prefill.port, prefill.pop3),
            ("pop.example.org", 995, true)
        );
        assert_eq!(prefill.username, "ada");
        assert_eq!(prefill.email, "ada@example.org");
        assert_eq!((prefill.smtp_port, prefill.smtp_starttls), (465, false));
    }

    #[test]
    fn without_settings_only_the_address_is_filled_in() {
        let prefill = Prefill::found(&found(None));
        assert_eq!(prefill.host, "");
        assert_eq!(prefill.username, "ada@example.org");
        assert_eq!(
            (prefill.port, prefill.smtp_port, prefill.smtp_starttls),
            (993, 587, true)
        );
        assert_eq!(Prefill::manual(" bob@über.example ").id, "bob@über.example");
    }

    #[test]
    fn an_edit_confirms_new_hosts_outside_the_address_domain() {
        let old = ["imap.example.org".to_owned(), "smtp.example.org".to_owned()];
        let typed = |hosts: &[&str]| {
            hosts
                .iter()
                .map(|&host| host.to_owned())
                .collect::<Vec<_>>()
        };
        // Unchanged (whatever the case), or inside the domain: nothing to confirm.
        let none: Vec<String> = Vec::new();
        let same = typed(&["IMAP.example.org.", "smtp.example.org"]);
        assert_eq!(changed_hosts_to_confirm(&old, &same, "example.org"), none);
        let inside = typed(&["mail.example.org", ""]);
        assert_eq!(changed_hosts_to_confirm(&old, &inside, "example.org"), none);
        assert_eq!(
            changed_hosts_to_confirm(
                &old,
                &typed(&["imap.attacker.example", "imap.attacker.example"]),
                "example.org"
            ),
            ["imap.attacker.example"]
        );
        // No address: every new host is confirmed.
        assert_eq!(
            changed_hosts_to_confirm(&old, &typed(&["mail.example.org"]), ""),
            ["mail.example.org"]
        );
    }

    #[test]
    fn url_hosts_are_found_in_what_was_typed() {
        assert_eq!(
            url_host("https://Cloud.Example.org/remote.php/dav"),
            "cloud.example.org"
        );
        assert_eq!(url_host("cloud.example.org"), "cloud.example.org");
        assert_eq!(url_host("http://ada@127.0.0.1:10080/"), "127.0.0.1");
        assert_eq!(url_host("https://[::1]:8443/dav"), "::1");
        assert_eq!(url_host(""), "");
    }

    #[test]
    fn oauth_only_and_unconfirmed_foreign_hosts_cannot_be_saved() {
        let foreign = ["mail.elsewhere.example".to_owned()];
        assert!(may_save(None, &[], false));
        let mut found = settings();
        assert!(may_save(Some(&found), &[], false));
        assert!(!may_save(Some(&found), &foreign, false));
        assert!(may_save(Some(&found), &foreign, true));
        found.sign_in = SignIn::OAuthOnly;
        assert!(!may_save(Some(&found), &[], true));
    }

    #[test]
    fn hosts_are_only_warned_about_when_the_account_can_be_saved() {
        let foreign = ["mail.elsewhere.example".to_owned()];
        assert!(warns_about_hosts(SignIn::Password, &foreign));
        assert!(warns_about_hosts(SignIn::AppPassword, &foreign));
        assert!(!warns_about_hosts(SignIn::OAuthOnly, &foreign));
        assert!(!warns_about_hosts(SignIn::Password, &[]));
    }

    #[test]
    fn google_hosts_are_matched_by_domain() {
        for host in ["imap.gmail.com", "IMAP.GoogleMail.com.", "gmail.com"] {
            assert!(google_host(host), "{host}");
        }
        for host in ["notgmail.com", "imap.gmail.com.evil.example", ""] {
            assert!(!google_host(host), "{host}");
        }
    }

    fn form(hosts: &[&str]) -> Vec<String> {
        hosts.iter().map(|host| (*host).to_owned()).collect()
    }

    #[test]
    fn the_hosts_to_confirm_follow_the_form() {
        let mut found = settings();
        found.incoming = Some(server(
            MailProtocol::Imap,
            "imap.attacker.example",
            993,
            false,
        ));
        found.foreign_hosts = vec!["imap.attacker.example".to_owned()];
        let domain = address_domain("ada@Example.org.");
        assert_eq!(domain, "example.org");
        let found_hosts = form(&["imap.attacker.example", "smtp.example.org"]);
        assert_eq!(
            hosts_to_confirm(&found, &domain, &found_hosts),
            ["imap.attacker.example"]
        );
        // Corrected to a server of the domain: nothing left to confirm.
        let corrected = form(&[" IMAP.example.org. ", "smtp.example.org"]);
        assert_eq!(
            hosts_to_confirm(&found, &domain, &corrected),
            Vec::<String>::new()
        );
        // A server the search did not find, typed in outside the domain, is confirmed too,
        // and so is a look-alike.
        let typed = form(&["imap.example.org", "smtp.example.org.evil.example"]);
        assert_eq!(
            hosts_to_confirm(&found, &domain, &typed),
            ["smtp.example.org.evil.example"]
        );
        // An empty SMTP server is none; a flagged contacts server stays.
        found.foreign_hosts.push("dav.elsewhere.example".to_owned());
        assert_eq!(
            hosts_to_confirm(&found, &domain, &form(&["imap.example.org", ""])),
            ["dav.elsewhere.example"]
        );
    }

    #[test]
    fn an_answer_after_the_step_closed_is_dropped() {
        let owner = Owner::new();
        let search = owner.with(|| Search {
            running: RwSignal::new(Some(7)),
            steps: RwSignal::new(Vec::new()),
            error: RwSignal::new(None),
        });
        assert!(search.answers(7));
        assert!(!search.answers(6));
        // Escape: the step and its signals are gone when the backend answers.
        owner.cleanup();
        assert!(!search.answers(7));
        search.stop();
    }

    #[test]
    fn steps_and_sources_read_well() {
        assert_eq!(
            step_text(&DiscoveryStep::ProviderDatabase("example.org".to_owned())),
            "Looking up example.org in Thunderbird's database…"
        );
        assert_eq!(
            source_text(&SettingsSource::Guess),
            "Guessed — please check"
        );
        assert_eq!(
            source_text(&SettingsSource::Domain("example.org".to_owned())),
            "From example.org"
        );
    }
}
