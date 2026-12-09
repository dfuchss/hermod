//! Signing and encryption in the compose window: the Sign and Encrypt toggles, the key of each
//! recipient, and the dialog that settles a changed, ambiguous or missing key. Sending stays
//! blocked until every recipient has a key the user accepted.

use crate::api;
use crate::dialog::Modal;
use crate::format;
use crate::state::{NoticeKind, Ui};
use hermod_protocol::{
    FoundKey, RecipientKey, RecipientKeyState, RecipientKeyStatus, SenderCrypto,
};
use icondata::Icon as IconData;
use leptos::prelude::*;
use leptos_icons::Icon;

/// Sign and encrypt state of one compose form.
#[derive(Clone, Copy)]
pub(crate) struct Protection {
    pub sign: RwSignal<bool>,
    pub encrypt: RwSignal<bool>,
    /// The sending account's key; `None` while loading.
    pub sender: RwSignal<Option<SenderCrypto>>,
    /// The recipients' keys; `None` while loading.
    pub keys: RwSignal<Option<Vec<RecipientKeyStatus>>>,
    /// Bumped to look the recipients' keys up again.
    pub revision: RwSignal<u32>,
    /// The recipient whose key the dialog settles.
    pub reviewing: RwSignal<Option<RecipientKeyStatus>>,
}

impl Protection {
    pub(crate) fn new(sign: bool, encrypt: bool) -> Self {
        Self {
            sign: RwSignal::new(sign),
            encrypt: RwSignal::new(encrypt),
            sender: RwSignal::new(None),
            keys: RwSignal::new(None),
            revision: RwSignal::new(0),
            reviewing: RwSignal::new(None),
        }
    }

    pub(crate) fn refresh_keys(self) {
        self.revision.update(|revision| *revision += 1);
    }

    /// Loads the account's key; `apply_defaults` turns signing and encryption on as the
    /// account wants for new messages.
    pub(crate) fn load_sender(self, account: String, apply_defaults: bool) {
        leptos::task::spawn_local(async move {
            let crypto = api::sender_crypto(&account)
                .await
                .unwrap_or_else(|error| SenderCrypto {
                    problem: Some(error),
                    ..SenderCrypto::default()
                });
            if crypto.problem.is_some() {
                self.sign.set(false);
                self.encrypt.set(false);
            } else if apply_defaults {
                self.sign.update(|sign| *sign |= crypto.sign_by_default);
                self.encrypt
                    .update(|encrypt| *encrypt |= crypto.encrypt_by_default);
            }
            self.sender.set(Some(crypto));
        });
    }

    /// Looks up the recipients' keys whenever encryption is on and the addresses changed.
    pub(crate) fn watch_keys(self, address_lists: impl Fn() -> Vec<String> + 'static) {
        Effect::new(move |_| {
            self.revision.track();
            if !self.encrypt.get() {
                return;
            }
            let lists = address_lists();
            self.keys.set(None);
            leptos::task::spawn_local(async move {
                let keys = api::recipient_keys(&lists).await.unwrap_or_default();
                self.keys.set(Some(keys));
            });
        });
    }

    /// Why the message cannot be sent as it is, if it cannot.
    pub(crate) fn blocked(self) -> Option<&'static str> {
        if !self.encrypt.get() {
            return None;
        }
        self.keys.with(|keys| match keys {
            None => Some("Looking up the recipients' keys…"),
            Some(keys) if keys.iter().any(|status| !is_ready(&status.state)) => {
                Some("Settle the keys above to send.")
            }
            Some(_) => None,
        })
    }
}

fn is_ready(state: &RecipientKeyState) -> bool {
    matches!(state, RecipientKeyState::Ready { .. })
}

/// The Sign and Encrypt toggles of the compose footer.
#[component]
pub(crate) fn ProtectionToggles(protection: Protection) -> impl IntoView {
    let problem = move || {
        protection
            .sender
            .with(|sender| sender.as_ref().and_then(|sender| sender.problem.clone()))
    };
    let unavailable = move || problem().is_some() || protection.sender.with(Option::is_none);
    let tooltip = move |what: &str| {
        problem().map_or_else(
            || what.to_owned(),
            |problem| format!("Not available: {problem}"),
        )
    };
    view! {
        <div class="protection-toggles" role="group" aria-label="OpenPGP">
            <button
                type="button"
                class="toggle-chip sign"
                aria-pressed=move || protection.sign.get().to_string()
                disabled=unavailable
                data-tooltip=move || tooltip("Sign with your OpenPGP key")
                on:click=move |_| protection.sign.update(|sign| *sign = !*sign)
            >
                <Icon icon=icondata::LuSignature />
                "Sign"
            </button>
            <button
                type="button"
                class="toggle-chip encrypt"
                aria-pressed=move || protection.encrypt.get().to_string()
                disabled=unavailable
                data-tooltip=move || tooltip("Encrypt for every recipient and you")
                on:click=move |_| protection.encrypt.update(|encrypt| *encrypt = !*encrypt)
            >
                {move || if protection.encrypt.get() {
                    view! { <Icon icon=icondata::LuLock /> }
                } else {
                    view! { <Icon icon=icondata::LuLockOpen /> }
                }}
                "Encrypt"
            </button>
        </div>
    }
}

/// The recipients' keys while encryption is on, with the dialog for keys that need the user.
#[component]
pub(crate) fn RecipientKeys(protection: Protection, has_bcc: Signal<bool>) -> impl IntoView {
    view! {
        <Show when=move || protection.encrypt.get()>
            <section class="recipient-keys" aria-label="Encryption keys">
                <header>
                    <Icon icon=icondata::LuLock />
                    <span>"Encrypted for these keys and yours"</span>
                    <span class="spacer"></span>
                    <span class="hint">"The subject is not encrypted."</span>
                </header>
                <ul>
                    {move || match protection.keys.get() {
                        None => view! { <li class="key-row loading">"Looking up keys…"</li> }.into_any(),
                        Some(keys) => keys
                            .into_iter()
                            .map(|status| view! { <KeyRow status protection /> })
                            .collect_view()
                            .into_any(),
                    }}
                </ul>
                <Show when=move || has_bcc.get()>
                    <p class="hint">
                        "Bcc recipients are encrypted to anonymously: the others can see that \
                         hidden recipients exist, but not who they are."
                    </p>
                </Show>
            </section>
        </Show>
        <KeyDialog protection />
    }
}

/// One recipient: address, key state and the action that settles it.
#[component]
fn KeyRow(status: RecipientKeyStatus, protection: Protection) -> impl IntoView {
    let (class, icon, label, detail, action) = describe(&status.state);
    let review = StoredValue::new(status.clone());
    view! {
        <li class=format!("key-row {class}")>
            <span class="key-state"><Icon icon /></span>
            <span class="key-address ellipsis">{status.address.clone()}</span>
            <span class="key-label">{label}</span>
            {detail.map(|detail| view! { <span class="fingerprint short">{detail}</span> })}
            {action.map(|action| view! {
                <button
                    type="button"
                    class="key-action"
                    on:click=move |_| protection.reviewing.set(Some(review.get_value()))
                >
                    {action}
                </button>
            })}
        </li>
    }
}

type RowParts = (
    &'static str,
    IconData,
    &'static str,
    Option<String>,
    Option<&'static str>,
);

fn describe(state: &RecipientKeyState) -> RowParts {
    match state {
        RecipientKeyState::Ready { key } if key.verified => (
            "ready verified",
            icondata::LuShieldCheck,
            "Verified key",
            Some(short_fingerprint(&key.fingerprint)),
            None,
        ),
        RecipientKeyState::Ready { key } => (
            "ready unverified",
            icondata::LuShieldAlert,
            "Unverified key",
            Some(short_fingerprint(&key.fingerprint)),
            None,
        ),
        RecipientKeyState::Changed { .. } => (
            "changed",
            icondata::LuTriangleAlert,
            "Key changed",
            None,
            Some("Review"),
        ),
        RecipientKeyState::Ambiguous { candidates } => (
            "ambiguous",
            icondata::LuKeyRound,
            if candidates.len() == 2 {
                "Two keys"
            } else {
                "Several keys"
            },
            None,
            Some("Choose"),
        ),
        RecipientKeyState::Missing => (
            "missing",
            icondata::LuKeyRound,
            "No key",
            None,
            Some("Look up"),
        ),
    }
}

/// The last 16 hex digits (the long key ID), grouped.
fn short_fingerprint(fingerprint: &str) -> String {
    let start = fingerprint.len().saturating_sub(16);
    format::fingerprint(fingerprint.get(start..).unwrap_or(fingerprint))
}

/// The dialog for the recipient being reviewed.
#[component]
fn KeyDialog(protection: Protection) -> impl IntoView {
    let open = Signal::derive(move || protection.reviewing.with(Option::is_some));
    let close = move || protection.reviewing.set(None);
    view! {
        <Modal open on_close=close class="key-dialog">
            {move || protection.reviewing.get().map(|status| {
                let address = status.address.clone();
                match status.state {
                    RecipientKeyState::Changed { pinned, pinned_still_usable, candidate } => view! {
                        <ChangedKey address pinned pinned_still_usable candidate protection />
                    }.into_any(),
                    RecipientKeyState::Ambiguous { candidates } => view! {
                        <ChooseKey address candidates protection />
                    }.into_any(),
                    RecipientKeyState::Missing => view! { <FindKey address protection /> }.into_any(),
                    RecipientKeyState::Ready { .. } => ().into_any(),
                }
            })}
        </Modal>
    }
}

/// Pins `fingerprint` for `address`, closes the dialog and looks the keys up again.
fn use_key(ui: Ui, protection: Protection, address: String, fingerprint: String, import: bool) {
    leptos::task::spawn_local(async move {
        let result = if import {
            api::import_recipient_key(&address, &fingerprint).await
        } else {
            api::pin_recipient_key(&address, &fingerprint).await
        };
        if ui.report(result).is_some() {
            ui.notify(
                NoticeKind::Success,
                format!("Hermod now encrypts to this key for {address}."),
            );
            protection.reviewing.set(None);
            protection.refresh_keys();
        }
    });
}

#[component]
fn DialogHeader(
    icon: IconData,
    title: String,
    text: &'static str,
    #[prop(optional)] warning: bool,
) -> impl IntoView {
    view! {
        <div class="dialog-header">
            <div class="dialog-icon" class:warning=warning><Icon icon /></div>
            <div>
                <h3>{title}</h3>
                <p>{text}</p>
            </div>
        </div>
    }
}

#[component]
fn ChangedKey(
    address: String,
    pinned: String,
    pinned_still_usable: bool,
    candidate: RecipientKey,
    protection: Protection,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let fingerprint = StoredValue::new(candidate.fingerprint.clone());
    let target = StoredValue::new(address.clone());
    let old_state = if pinned_still_usable {
        "Still usable"
    } else {
        "No longer usable"
    };
    view! {
        <div class="dialog-body">
            <DialogHeader
                icon=icondata::LuTriangleAlert
                title=format!("The key of {address} changed")
                text="Hermod encrypted to another key for this address before."
                warning=true
            />
            <p class="dialog-text">
                "A new key can mean that the recipient replaced theirs — or that someone wants to \
                 read your mail. Compare the new fingerprint with the recipient (in person or by \
                 phone) before you trust it."
            </p>
            <div class="key-compare">
                <div class="key-card old">
                    <span class="key-card-label">"Used until now"</span>
                    <span class="fingerprint">{format::fingerprint(&pinned)}</span>
                    <span class="key-card-meta">{old_state}</span>
                </div>
                <KeyCard key=candidate label="New key" />
            </div>
            <div class="dialog-actions">
                <button type="button" on:click=move |_| protection.reviewing.set(None)>"Cancel"</button>
                <button
                    type="button"
                    class="primary"
                    on:click=move |_| use_key(ui, protection, target.get_value(), fingerprint.get_value(), false)
                >
                    "Trust the new key"
                </button>
            </div>
        </div>
    }
}

/// A key's fingerprint, creation day and whether it is verified.
#[component]
fn KeyCard(key: RecipientKey, label: &'static str) -> impl IntoView {
    view! {
        <div class="key-card">
            <span class="key-card-label">{label}</span>
            <span class="fingerprint">{format::fingerprint(&key.fingerprint)}</span>
            <span class="key-card-meta">
                {key.created.map(|created| format!("Created {} · ", format::day(created)))}
                {verified_badge(key.verified)}
            </span>
        </div>
    }
}

fn verified_badge(verified: bool) -> impl IntoView {
    if verified {
        view! { <span class="badge verified"><Icon icon=icondata::LuShieldCheck />"Verified"</span> }.into_any()
    } else {
        view! { <span class="badge unverified"><Icon icon=icondata::LuShieldAlert />"Not verified"</span> }.into_any()
    }
}

#[component]
fn ChooseKey(
    address: String,
    candidates: Vec<RecipientKey>,
    protection: Protection,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let chosen = RwSignal::new(None::<String>);
    let target = StoredValue::new(address.clone());
    let cards = candidates
        .into_iter()
        .map(|key| {
            let fingerprint = key.fingerprint.clone();
            let selected = fingerprint.clone();
            view! {
                <label class="key-choice" class:selected=move || chosen.get().as_deref() == Some(selected.as_str())>
                    <input
                        type="radio"
                        name="key-choice"
                        on:change=move |_| chosen.set(Some(fingerprint.clone()))
                    />
                    <KeyCard key label="Key" />
                </label>
            }
        })
        .collect_view();
    view! {
        <div class="dialog-body">
            <DialogHeader
                icon=icondata::LuKeyRound
                title=format!("Choose a key for {address}")
                text="Several keys belong to this address and none is clearly the right one."
            />
            <p class="dialog-text">"Ask the recipient which fingerprint is theirs. Hermod remembers your choice."</p>
            <div class="key-choices">{cards}</div>
            <div class="dialog-actions">
                <button type="button" on:click=move |_| protection.reviewing.set(None)>"Cancel"</button>
                <button
                    type="button"
                    class="primary"
                    disabled=move || chosen.with(Option::is_none)
                    on:click=move |_| {
                        if let Some(fingerprint) = chosen.get_untracked() {
                            use_key(ui, protection, target.get_value(), fingerprint, false);
                        }
                    }
                >
                    "Use this key"
                </button>
            </div>
        </div>
    }
}

#[component]
fn FindKey(address: String, protection: Protection) -> impl IntoView {
    let found = RwSignal::new(None::<Result<Vec<FoundKey>, String>>);
    let searching = RwSignal::new(false);
    let target = StoredValue::new(address.clone());
    let search = move |_| {
        searching.set(true);
        leptos::task::spawn_local(async move {
            found.set(Some(api::locate_recipient_key(&target.get_value()).await));
            searching.set(false);
        });
    };
    view! {
        <div class="dialog-body">
            <DialogHeader
                icon=icondata::LuKeyRound
                title=format!("No key for {address}")
                text="Without the recipient's key, Hermod cannot encrypt to them."
            />
            <p class="dialog-text">
                "Hermod can ask the recipient's mail provider (Web Key Directory) and the \
                 keyserver. Nothing is imported until you choose a key."
            </p>
            {move || found.get().map(|result| view! { <FoundKeys result target protection /> })}
            <div class="dialog-actions">
                <button type="button" on:click=move |_| protection.reviewing.set(None)>"Close"</button>
                <button type="button" class="primary" disabled=searching on:click=search>
                    <Icon icon=icondata::LuSearch />
                    {move || if searching.get() { "Looking up…" } else { "Look up on the network" }}
                </button>
            </div>
        </div>
    }
}

#[component]
fn FoundKeys(
    result: Result<Vec<FoundKey>, String>,
    target: StoredValue<String>,
    protection: Protection,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    match result {
        Err(error) => view! { <p class="form-error" role="alert"><Icon icon=icondata::LuCircleAlert />{error}</p> }.into_any(),
        Ok(keys) if keys.is_empty() => view! {
            <p class="dialog-text muted">"No key found. Ask the recipient for their key, or send without encryption."</p>
        }.into_any(),
        Ok(keys) => keys
            .into_iter()
            .map(|key| {
                let fingerprint = StoredValue::new(key.fingerprint.clone());
                view! {
                    <div class="key-card found">
                        <span class="key-card-label">{key.user_ids.join(", ")}</span>
                        <span class="fingerprint">{format::fingerprint(&key.fingerprint)}</span>
                        <span class="key-card-meta">
                            {key.created.map(|created| format!("Created {}", format::day(created)))}
                        </span>
                        <button
                            type="button"
                            class="key-action"
                            on:click=move |_| use_key(ui, protection, target.get_value(), fingerprint.get_value(), true)
                        >
                            "Import and use"
                        </button>
                    </div>
                }
            })
            .collect_view()
            .into_any(),
    }
}
