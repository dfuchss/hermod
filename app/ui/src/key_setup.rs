//! Setting up the account's own `OpenPGP` key, after adding an account and from its security
//! settings: with no usable key for its addresses, make one (`GnuPG` asks for the passphrase in
//! its own window; Hermod never sees it), import a key file, or skip; with keys, confirm or
//! pick one. Then whether new mail starts signed or encrypted: encryption only if the user
//! turns it on. Also the key backup, the S/MIME certificate import and the one-time notice of
//! an own key that expires soon.

use crate::dialog::Modal;
use crate::format;
use crate::icon::Icon;
use crate::settings::DialogHeading;
use crate::state::{NoticeKind, Ui};
use crate::tauri::call;
use hermod_protocol::{
    ImportedCertificate, KeyExpiryWarning, NewOwnKey, OwnKey, OwnKeyChoice, OwnKeys,
};
use leptos::prelude::*;
use serde::Serialize;

/// The expiries a new key can get; the second (two years) is preselected.
const EXPIRY_CHOICES: [(&str, Option<u32>); 4] = [
    ("1 year", Some(365)),
    ("2 years", Some(730)),
    ("5 years", Some(1826)),
    ("Never", None),
];
const DEFAULT_EXPIRY: usize = 1;

/// Where the webview remembers the expiry notices it showed, one marker a line.
const SEEN_WARNINGS: &str = "hermod.key-expiry-notices";

/// Where the setup is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    Loading,
    /// gpg is not installed.
    Unavailable,
    /// No usable key: make one, import one, or skip.
    Offer,
    /// Keys exist: confirm or pick one.
    Pick,
    Create,
    /// The key to use, and how new mail starts.
    Finish(OwnKey),
}

/// The first step for the account's key situation.
pub(crate) fn first_step(own: &OwnKeys) -> Step {
    if !own.available {
        Step::Unavailable
    } else if own.keys.is_empty() {
        Step::Offer
    } else {
        Step::Pick
    }
}

/// The key picked at first: the configured one if usable, else the first.
pub(crate) fn preselected(own: &OwnKeys) -> Option<String> {
    own.configured
        .as_ref()
        .and_then(|configured| {
            own.keys
                .iter()
                .find(|key| key.fingerprint.eq_ignore_ascii_case(configured))
        })
        .or_else(|| own.keys.first())
        .map(|key| key.fingerprint.clone())
}

/// One line about a key: its user ID and expiry.
pub(crate) fn key_summary(key: &OwnKey) -> String {
    let user_id = key.user_ids.first().map_or("", String::as_str);
    let expiry = key.expires.map_or_else(
        || "does not expire".to_owned(),
        |expires| format!("expires {}", format::day(expires)),
    );
    format!("{user_id} · {expiry}")
}

/// What an expiry notice is remembered by: the key and its expiry (a renewed key warns again).
fn notice_marker(warning: &KeyExpiryWarning) -> String {
    format!("{}:{}", warning.fingerprint, warning.expires)
}

/// The warnings not shown before.
fn unseen(warnings: Vec<KeyExpiryWarning>, seen: &[String]) -> Vec<KeyExpiryWarning> {
    warnings
        .into_iter()
        .filter(|warning| !seen.contains(&notice_marker(warning)))
        .collect()
}

fn expiry_notice(warning: &KeyExpiryWarning) -> String {
    format!(
        "The OpenPGP key of {} expires on {}. Extend it with GnuPG, or set up a new key in \
         Settings › Security.",
        warning.account,
        format::day(warning.expires)
    )
}

/// Shows each own key that expires within 30 days once (per key and expiry).
pub(crate) async fn notify_expiring_keys(ui: Ui) {
    let Ok(warnings) = call::<Vec<KeyExpiryWarning>>("own_key_warnings", ()).await else {
        return;
    };
    let storage = web_sys::window().and_then(|window| window.local_storage().ok().flatten());
    let mut seen: Vec<String> = storage
        .as_ref()
        .and_then(|storage| storage.get_item(SEEN_WARNINGS).ok().flatten())
        .map_or_default(|text| text.lines().map(str::to_owned).collect());
    let new = unseen(warnings, &seen);
    if new.is_empty() {
        return;
    }
    for warning in &new {
        ui.notify(NoticeKind::Info, expiry_notice(warning));
        seen.push(notice_marker(warning));
    }
    if let Some(storage) = storage {
        let _ = storage.set_item(SEEN_WARNINGS, &seen.join("\n"));
    }
}

#[derive(Serialize)]
struct AccountArgument<'a> {
    account: &'a str,
}

/// The setup's state, shared by its steps.
#[derive(Clone, Copy)]
struct Setup {
    ui: Ui,
    account: StoredValue<String>,
    own: RwSignal<OwnKeys>,
    step: RwSignal<Step>,
    chosen: RwSignal<Option<String>>,
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>>,
}

impl Setup {
    fn new(account: String) -> Self {
        Self {
            ui: expect_context::<Ui>(),
            account: StoredValue::new(account),
            own: RwSignal::new(OwnKeys::default()),
            step: RwSignal::new(Step::Loading),
            chosen: RwSignal::new(None),
            busy: RwSignal::new(false),
            error: RwSignal::new(None),
        }
    }

    fn load(self) {
        leptos::task::spawn_local(async move {
            let account = self.account.get_value();
            match call::<OwnKeys>("own_keys", AccountArgument { account: &account }).await {
                Ok(own) => {
                    let _ = self.chosen.try_set(preselected(&own));
                    let _ = self.step.try_set(first_step(&own));
                    let _ = self.own.try_set(own);
                }
                Err(message) => {
                    let _ = self.error.try_set(Some(message));
                    let _ = self.step.try_set(Step::Unavailable);
                }
            }
        });
    }

    /// Runs `work` with the setup busy; its error is shown.
    fn run(self, work: impl Future<Output = Result<(), String>> + 'static) {
        self.busy.set(true);
        self.error.set(None);
        leptos::task::spawn_local(async move {
            if let Err(message) = work.await {
                let _ = self.error.try_set(Some(message));
            }
            let _ = self.busy.try_set(false);
        });
    }

    fn import(self) {
        self.run(async move {
            #[derive(Serialize)]
            struct Arguments {
                account: String,
            }
            let account = self.account.get_value();
            let imported =
                call::<Option<Vec<OwnKey>>>("import_own_key", Arguments { account }).await?;
            match imported {
                None => Ok(()),
                Some(keys) if keys.is_empty() => Err(
                    "The key was imported, but it is expired, revoked or cannot sign.".to_owned(),
                ),
                Some(mut keys) => {
                    let _ = self.step.try_set(Step::Finish(keys.remove(0)));
                    Ok(())
                }
            }
        });
    }
}

/// The whole setup for `account`; `done` when it is finished or skipped.
#[component]
pub(crate) fn KeySetup(
    account: String,
    done: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let setup = Setup::new(account);
    setup.load();
    let body = move || {
        match setup.step.get() {
        Step::Loading => view! { <p class="hint">"Looking for your OpenPGP keys…"</p> }.into_any(),
        Step::Unavailable => view! {
            <p class="hint">"GnuPG is not installed, so Hermod cannot sign or encrypt with OpenPGP. Install GnuPG 2.4 or newer and set up a key later in Settings › Security."</p>
        }
        .into_any(),
        Step::Offer => view! { <OfferStep setup /> }.into_any(),
        Step::Pick => view! { <PickStep setup done /> }.into_any(),
        Step::Create => view! { <CreateStep setup /> }.into_any(),
        Step::Finish(key) => view! { <FinishStep setup key done /> }.into_any(),
    }
    };
    // These steps have their own actions (Pick's include Skip).
    let own_actions = move || {
        matches!(
            setup.step.get(),
            Step::Finish(_) | Step::Create | Step::Pick
        )
    };
    view! {
        <div class="dialog-body form key-setup">
            <DialogHeading icon=icondata::LuKeyRound title="Your OpenPGP key"
                text="With your own key, Hermod signs your mail and others can encrypt mail to you." />
            {body}
            {move || setup.error.get().map(|message| view! { <p class="form-error" role="alert"><Icon icon=icondata::LuCircleAlert />{message}</p> })}
            <Show when=move || !own_actions()>
                <div class="dialog-actions">
                    <button type="button" on:click=move |_| done() disabled=move || setup.busy.get()>"Skip"</button>
                </div>
            </Show>
        </div>
    }
}

/// No usable key: the three ways on.
#[component]
fn OfferStep(setup: Setup) -> impl IntoView {
    let addresses = move || setup.own.with(|own| own.addresses.join(", "));
    view! {
        <p>"No key in your GnuPG keyring belongs to " <strong>{addresses}</strong> "."</p>
        <div class="key-choices">
            <button type="button" class="key-choice primary" on:click=move |_| setup.step.set(Step::Create)>
                <Icon icon=icondata::LuSparkles />
                <span><strong>"Create a key"</strong>" (recommended)"<span class="hint">"A modern Ed25519 key; GnuPG asks for its passphrase."</span></span>
            </button>
            <button type="button" class="key-choice" disabled=move || setup.busy.get() on:click=move |_| setup.import()>
                <Icon icon=icondata::LuFolderInput />
                <span><strong>"Import a key file"</strong><span class="hint">"Your existing secret key, exported from GnuPG or another app."</span></span>
            </button>
        </div>
    }
}

/// Keys exist: confirm the one or pick among several; Skip sits with "Use this key".
#[component]
fn PickStep(setup: Setup, done: impl Fn() + Copy + Send + Sync + 'static) -> impl IntoView {
    let keys = move || setup.own.with(|own| own.keys.clone());
    let choose = move |_| {
        let picked = setup.chosen.get_untracked().and_then(|chosen| {
            setup.own.with_untracked(|own| {
                own.keys
                    .iter()
                    .find(|key| key.fingerprint == chosen)
                    .cloned()
            })
        });
        if let Some(key) = picked {
            setup.step.set(Step::Finish(key));
        }
    };
    view! {
        <p>{move || if keys().len() == 1 { "Hermod uses this key of your GnuPG keyring:" } else { "Several keys fit; choose the one Hermod uses:" }}</p>
        <div class="key-options" role="radiogroup" aria-label="Your keys">
            {move || keys().into_iter().map(|key| {
                let fingerprint = key.fingerprint.clone();
                let checked = { let fingerprint = fingerprint.clone(); move || setup.chosen.get().as_deref() == Some(fingerprint.as_str()) };
                view! {
                    <label class="key-option">
                        <input type="radio" name="own-key" prop:checked=checked
                            on:change=move |_| setup.chosen.set(Some(fingerprint.clone())) />
                        <span>{key_summary(&key)}<span class="hint mono">{format::fingerprint(&key.fingerprint)}</span></span>
                    </label>
                }
            }).collect_view()}
        </div>
        <p class="hint key-alternatives">
            "Or "
            <button type="button" class="link-button" on:click=move |_| setup.step.set(Step::Create)>"create a new key"</button>
            " or "
            <button type="button" class="link-button" disabled=move || setup.busy.get() on:click=move |_| setup.import()>"import a key file"</button>
            "."
        </p>
        <div class="dialog-actions">
            <button type="button" on:click=move |_| done() disabled=move || setup.busy.get()>"Skip"</button>
            <button type="button" class="primary" on:click=choose disabled=move || setup.chosen.with(Option::is_none)>"Use this key"</button>
        </div>
    }
}

/// The new key's name, address and expiry.
#[component]
fn CreateStep(setup: Setup) -> impl IntoView {
    let name = RwSignal::new(setup.own.with_untracked(|own| own.name.clone()));
    let email = RwSignal::new(
        setup
            .own
            .with_untracked(|own| own.addresses.first().cloned().unwrap_or_default()),
    );
    let expiry = RwSignal::new(DEFAULT_EXPIRY);
    let create = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let key = NewOwnKey {
            name: name.get_untracked(),
            email: email.get_untracked(),
            expires_in_days: EXPIRY_CHOICES
                .get(expiry.get_untracked())
                .and_then(|choice| choice.1),
        };
        setup.run(async move {
            #[derive(Serialize)]
            struct Arguments {
                account: String,
                key: NewOwnKey,
            }
            let account = setup.account.get_value();
            let created = call::<OwnKey>("create_own_key", Arguments { account, key }).await?;
            let _ = setup.step.try_set(Step::Finish(created));
            Ok(())
        });
    };
    let back = move |_| setup.step.set(first_step(&setup.own.get_untracked()));
    view! {
        <form class="form" on:submit=create>
            <div class="row-fields equal">
                <label>"Name" <input bind:value=name placeholder="Ada Lovelace" /></label>
                <label>"Address"
                    <select on:change=move |event| email.set(event_target_value(&event))>
                        {move || setup.own.with(|own| own.addresses.clone()).into_iter().map(|address| {
                            let selected = { let address = address.clone(); move || email.get() == address };
                            view! { <option value=address.clone() selected=selected>{address.clone()}</option> }
                        }).collect_view()}
                    </select>
                </label>
            </div>
            <label>"Expires after"
                <select on:change=move |event| expiry.set(event_target_value(&event).parse().unwrap_or(DEFAULT_EXPIRY))>
                    {EXPIRY_CHOICES.iter().enumerate().map(|(index, (label, _))| view! {
                        <option value=index.to_string() selected=move || expiry.get() == index>{*label}</option>
                    }).collect_view()}
                </select>
            </label>
            <p class="hint"><Icon icon=icondata::LuLock />" GnuPG asks for the key's passphrase in its own window; Hermod never sees it. You can extend the expiry later with GnuPG."</p>
            <div class="dialog-actions">
                <button type="button" on:click=back disabled=move || setup.busy.get()>"Back"</button>
                <button type="submit" class="primary" disabled=move || setup.busy.get()>
                    {move || if setup.busy.get() { "Creating… (enter the passphrase in GnuPG's window)" } else { "Create key" }}
                </button>
            </div>
        </form>
    }
}

/// The chosen key, and whether new mail starts signed and encrypted.
#[component]
fn FinishStep(
    setup: Setup,
    key: OwnKey,
    done: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let sign = RwSignal::new(true);
    // Encryption stays as it was (off for a new account) unless the user turns it on.
    let encrypt = RwSignal::new(setup.own.with_untracked(|own| own.encrypt_by_default));
    let fingerprint = key.fingerprint.clone();
    let finish = move |_| {
        let choice = OwnKeyChoice {
            fingerprint: fingerprint.clone(),
            sign_by_default: sign.get_untracked(),
            encrypt_by_default: encrypt.get_untracked(),
        };
        setup.run(async move {
            #[derive(Serialize)]
            struct Arguments {
                account: String,
                choice: OwnKeyChoice,
            }
            let account = setup.account.get_value();
            call::<()>("use_own_key", Arguments { account, choice }).await?;
            setup
                .ui
                .notify(NoticeKind::Success, "Your OpenPGP key is set up.");
            done();
            Ok(())
        });
    };
    view! {
        <dl class="key-facts">
            <dt>"Key"</dt><dd>{key_summary(&key)}</dd>
            <dt>"Fingerprint"</dt><dd class="mono">{format::fingerprint(&key.fingerprint)}</dd>
        </dl>
        <label class="check-row"><input type="checkbox" bind:checked=sign />"Sign new mail by default"</label>
        <label class="check-row"><input type="checkbox" bind:checked=encrypt />"Encrypt new mail by default (when every recipient has a key)"</label>
        <p class="hint">"Autocrypt stays as configured: it sends your public key along with your mail."</p>
        <div class="dialog-actions">
            <button type="button" on:click=move |_| done() disabled=move || setup.busy.get()>"Not now"</button>
            <button type="button" class="primary" on:click=finish disabled=move || setup.busy.get()>"Use this key"</button>
        </div>
    }
}

/// The setup in a dialog of its own (from the settings).
#[component]
pub(crate) fn KeySetupDialog(
    open: RwSignal<bool>,
    account: Signal<String>,
    done: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let close = move || {
        open.set(false);
        done();
    };
    view! {
        <Modal open=open on_close=move || open.set(false)>
            {move || view! { <KeySetup account=account.get_untracked() done=close /> }}
        </Modal>
    }
}

#[derive(Serialize)]
struct ExportArguments {
    account: String,
    fingerprint: String,
    secret: bool,
}

async fn export(ui: Ui, arguments: ExportArguments) {
    let secret = arguments.secret;
    if let Some(true) = ui.report(call::<bool>("export_own_key", arguments).await) {
        let what = if secret { "secret key" } else { "public key" };
        ui.notify(NoticeKind::Success, format!("Saved your {what}."));
    }
}

/// Saves the public key, or behind a warning the secret key, to a file the user picks.
#[component]
pub(crate) fn KeyBackup(
    account: Signal<String>,
    fingerprint: Signal<Option<String>>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let warning = RwSignal::new(false);
    let start = move |secret: bool| {
        let Some(fingerprint) = fingerprint.get_untracked() else {
            return;
        };
        let arguments = ExportArguments {
            account: account.get_untracked(),
            fingerprint,
            secret,
        };
        leptos::task::spawn_local(export(ui, arguments));
    };
    view! {
        <div class="key-backup">
            <button type="button" disabled=move || fingerprint.with(Option::is_none) on:click=move |_| start(false)>"Export public key…"</button>
            <button type="button" disabled=move || fingerprint.with(Option::is_none) on:click=move |_| warning.set(true)>"Back up secret key…"</button>
        </div>
        <Modal open=warning on_close=move || warning.set(false)>
            <div class="dialog-body">
                <DialogHeading icon=icondata::LuTriangleAlert warning=true title="Back up your secret key?"
                    text="Anyone with this file and your passphrase can read your encrypted mail and sign as you. GnuPG asks for the passphrase; the file is readable by you only. Keep it offline, on an encrypted drive." />
                <div class="dialog-actions">
                    <button type="button" autofocus on:click=move |_| warning.set(false)>"Cancel"</button>
                    <button type="button" class="danger-button" on:click=move |_| { warning.set(false); start(true); }>"Save secret key…"</button>
                </div>
            </div>
        </Modal>
    }
}

/// Imports a `.p12` file into gpgsm and names the certificate it brought.
#[component]
pub(crate) fn SmimeImport() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let imported = RwSignal::new(None::<ImportedCertificate>);
    let import = move |_| {
        leptos::task::spawn_local(async move {
            let result = call::<Option<ImportedCertificate>>("import_smime_certificate", ()).await;
            if let Some(Some(certificate)) = ui.report(result) {
                ui.notify(NoticeKind::Success, "Imported your S/MIME certificate.");
                let _ = imported.try_set(Some(certificate));
            }
        });
    };
    let summary = move || {
        imported.get().map(|certificate| {
            let expiry = certificate.expires.map_or_else(|| "no expiry".to_owned(), |expires| format!("valid until {}", format::day(expires)));
            view! { <span class="hint imported-certificate">{format!("{} · {expiry}", certificate.subject)}</span> }
        })
    };
    view! {
        <span class="smime-import">
            <button type="button" on:click=import>"Import .p12…"</button>
            {summary}
        </span>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(fingerprint: &str) -> OwnKey {
        OwnKey {
            fingerprint: fingerprint.to_owned(),
            user_ids: vec!["Ada <ada@example.org>".to_owned()],
            created: Some(1_800_000_000),
            expires: Some(1_863_072_000),
            expiring_soon: false,
        }
    }

    #[test]
    fn the_first_step_follows_the_keys_found() {
        let none = OwnKeys {
            available: true,
            ..OwnKeys::default()
        };
        assert_eq!(first_step(&none), Step::Offer);
        assert_eq!(first_step(&OwnKeys::default()), Step::Unavailable);
        let some = OwnKeys {
            available: true,
            keys: vec![key("AA")],
            ..OwnKeys::default()
        };
        assert_eq!(first_step(&some), Step::Pick);
    }

    #[test]
    fn the_configured_key_is_preselected_if_it_is_usable() {
        let mut own = OwnKeys {
            available: true,
            keys: vec![key("AA"), key("BB")],
            ..OwnKeys::default()
        };
        assert_eq!(preselected(&own).as_deref(), Some("AA"));
        own.configured = Some("bb".to_owned());
        assert_eq!(preselected(&own).as_deref(), Some("BB"));
        own.configured = Some("CC".to_owned());
        assert_eq!(preselected(&own).as_deref(), Some("AA"));
        assert_eq!(preselected(&OwnKeys::default()), None);
    }

    #[test]
    fn keys_are_summed_up_with_their_expiry() {
        assert_eq!(
            key_summary(&key("AA")),
            "Ada <ada@example.org> · expires 14 Jan 2029"
        );
        let never = OwnKey {
            expires: None,
            ..key("AA")
        };
        assert_eq!(
            key_summary(&never),
            "Ada <ada@example.org> · does not expire"
        );
    }

    #[test]
    fn two_years_is_the_default_expiry() {
        assert_eq!(EXPIRY_CHOICES[DEFAULT_EXPIRY], ("2 years", Some(730)));
    }

    #[test]
    fn each_expiry_notice_shows_once_per_key_and_expiry() {
        let warning = KeyExpiryWarning {
            account: "work".to_owned(),
            fingerprint: "AA".to_owned(),
            expires: 1_800_000_000,
        };
        let seen = vec![notice_marker(&warning)];
        assert_eq!(unseen(vec![warning.clone()], &seen), Vec::new());
        assert_eq!(unseen(vec![warning.clone()], &[]), vec![warning.clone()]);
        let renewed = KeyExpiryWarning {
            expires: 1_900_000_000,
            ..warning.clone()
        };
        assert_eq!(unseen(vec![renewed.clone()], &seen), [renewed]);
        assert!(expiry_notice(&warning).contains("work"));
    }
}
