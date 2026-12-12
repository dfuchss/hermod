//! Signing and encryption in the compose window: the scheme (`OpenPGP` or S/MIME, chosen by
//! the recipients' keys where they agree), the Sign and Encrypt toggles, the key or certificate
//! of each recipient, and the dialog that settles a changed, ambiguous or missing one. Sending
//! stays blocked until every recipient has a key the user accepted.

use crate::api;
use crate::dialog::Modal;
use crate::format;
use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use hermod_protocol::{
    AutocryptAdvice, AutocryptRecommendation, EncryptionChoice, FoundKey, KeySource,
    ProtectionScheme, RecipientKey, RecipientKeyState, RecipientKeyStatus, SchemeChoice,
    SenderCrypto,
};
use icondata::Icon as IconData;
use leptos::prelude::*;

/// Sign and encrypt state of one compose form.
#[derive(Clone, Copy)]
pub(crate) struct Protection {
    /// `OpenPGP` or S/MIME.
    pub scheme: RwSignal<ProtectionScheme>,
    /// The user picked the scheme: the recipients no longer change it.
    scheme_picked: RwSignal<bool>,
    /// What the recipients' keys say about the scheme; `None` while unknown.
    pub choice: RwSignal<Option<SchemeChoice>>,
    pub sign: RwSignal<bool>,
    pub encrypt: RwSignal<bool>,
    /// The user turned encryption off themselves: the account's default no longer turns it
    /// on, and an account that encrypts by default lets the message go unencrypted.
    pub unencrypted_chosen: RwSignal<bool>,
    /// The sending account's key; `None` while loading.
    pub sender: RwSignal<Option<SenderCrypto>>,
    /// Counts the key checks started, so a check that is overtaken (the account was switched
    /// meanwhile) is ignored when it finishes.
    sender_requests: RwSignal<u32>,
    /// The recipients' keys; `None` while loading.
    pub keys: RwSignal<Option<Vec<RecipientKeyStatus>>>,
    /// Bumped to look the recipients' keys up again.
    pub revision: RwSignal<u32>,
    /// The recipient whose key the dialog settles.
    pub reviewing: RwSignal<Option<RecipientKeyStatus>>,
    /// What Autocrypt suggests for these recipients (`OpenPGP` only); `None` while unknown.
    autocrypt: RwSignal<Option<AutocryptAdvice>>,
}

impl Protection {
    /// `picked`: the scheme is the user's (an edit of refused mail), not the recipients'.
    pub(crate) fn new(
        scheme: ProtectionScheme,
        picked: bool,
        sign: bool,
        encrypt: bool,
        encryption_choice: EncryptionChoice,
    ) -> Self {
        Self {
            scheme: RwSignal::new(scheme),
            scheme_picked: RwSignal::new(picked),
            choice: RwSignal::new(None),
            sign: RwSignal::new(sign),
            encrypt: RwSignal::new(encrypt),
            unencrypted_chosen: RwSignal::new(!encryption_choice.is_automatic()),
            sender: RwSignal::new(None),
            sender_requests: RwSignal::new(0),
            keys: RwSignal::new(None),
            revision: RwSignal::new(0),
            reviewing: RwSignal::new(None),
            autocrypt: RwSignal::new(None),
        }
    }

    /// The user turns encryption on or off; off is their explicit choice to send unencrypted.
    fn toggle_encryption(self) {
        let encrypt = !self.encrypt.get_untracked();
        self.unencrypted_chosen.set(!encrypt);
        self.encrypt.set(encrypt);
    }

    pub(crate) fn refresh_keys(self) {
        self.revision.update(|revision| *revision += 1);
    }

    /// The user picks `scheme`; the recipients' keys no longer change it.
    fn pick(self, scheme: ProtectionScheme) {
        self.scheme_picked.set(true);
        self.scheme.set(scheme);
    }

    /// Whether both schemes are usable for this message, so the user may switch between them.
    fn switchable(self) -> bool {
        self.choice.with(|choice| is_switchable(choice.as_ref()))
    }

    /// Whether the account has no own key of the scheme: encrypting works, to the
    /// recipients only.
    fn no_own_key(self) -> bool {
        self.sender
            .with(|sender| sender.as_ref().is_some_and(|sender| sender.no_own_key))
    }

    /// Whether the recipients need the user to pick a scheme first.
    fn must_pick(self) -> bool {
        !self.scheme_picked.get()
            && self
                .choice
                .with(|choice| matches!(choice, Some(SchemeChoice::Ask { .. })))
    }

    /// Asks which scheme the recipients' keys call for whenever the account or the addresses
    /// change, and follows it unless the user picked one.
    pub(crate) fn watch_scheme(
        self,
        account: impl Fn() -> String + 'static,
        address_lists: impl Fn() -> Vec<String> + 'static,
    ) {
        Effect::new(move |_| {
            self.revision.track();
            let account = account();
            let lists = address_lists();
            leptos::task::spawn_local(async move {
                let Ok(choice) = api::scheme_choice(&account, &lists).await else {
                    return;
                };
                // Without a switch the user has no say: the one usable scheme is used.
                if let SchemeChoice::Use {
                    scheme, switchable, ..
                } = choice
                    && (!switchable || !self.scheme_picked.get_untracked())
                    && self.scheme.get_untracked() != scheme
                {
                    self.scheme.set(scheme);
                }
                self.choice.set(Some(choice));
            });
        });
    }

    /// Loads the account's key for the scheme (again whenever the account or the scheme
    /// changes) and turns encryption on if the account encrypts by default, unless the user
    /// turned it off; `new_message` also turns signing on as the account wants. Nothing here
    /// ever turns them off: if the key has a problem, what was asked for stays on and blocks
    /// sending, so no message meant to be encrypted (a reply to encrypted mail) goes out in
    /// clear unless the user turns encryption off.
    pub(crate) fn load_sender(self, account: String, new_message: bool) {
        self.sender.set(None);
        self.sender_requests
            .update(|count| *count = count.wrapping_add(1));
        let request = self.sender_requests.get_untracked();
        leptos::task::spawn_local(async move {
            let crypto = api::sender_crypto(&account, self.scheme.get_untracked())
                .await
                .unwrap_or_else(|error| SenderCrypto {
                    problem: Some(error),
                    ..SenderCrypto::default()
                });
            if !is_latest_request(request, self.sender_requests.get_untracked()) {
                return;
            }
            let wanted = (self.sign.get_untracked(), self.encrypt.get_untracked());
            let declined = self.unencrypted_chosen.get_untracked();
            let (sign, encrypt) = toggles_once_loaded(wanted, &crypto, new_message, declined);
            self.sign.set(sign);
            self.encrypt.set(encrypt);
            self.sender.set(Some(crypto));
        });
    }

    /// Asks Autocrypt for its recommendation whenever the account or the addresses change.
    /// It is only ever shown as a suggestion: encryption stays as the user set it.
    pub(crate) fn watch_autocrypt(
        self,
        account: impl Fn() -> String + 'static,
        address_lists: impl Fn() -> Vec<String> + 'static,
    ) {
        Effect::new(move |_| {
            self.revision.track();
            let account = account();
            let lists = address_lists();
            leptos::task::spawn_local(async move {
                let advice = api::autocrypt_advice(&account, &lists).await.ok();
                self.autocrypt.set(advice);
            });
        });
    }

    /// Looks up the recipients' keys whenever encryption is on and the account or the
    /// addresses changed.
    pub(crate) fn watch_keys(
        self,
        account: impl Fn() -> String + 'static,
        address_lists: impl Fn() -> Vec<String> + 'static,
    ) {
        Effect::new(move |_| {
            self.revision.track();
            let scheme = self.scheme.get();
            if !self.encrypt.get() {
                return;
            }
            let account = account();
            let lists = address_lists();
            self.keys.set(None);
            leptos::task::spawn_local(async move {
                let keys = api::recipient_keys(&account, scheme, &lists)
                    .await
                    .unwrap_or_default();
                // A lookup for the scheme the user just left is not shown.
                if self.scheme.get_untracked() == scheme {
                    self.keys.set(Some(keys));
                }
            });
        });
    }

    /// Why the message cannot be sent as it is, if it cannot.
    pub(crate) fn blocked(self) -> Option<&'static str> {
        let wanted = (self.sign.get(), self.encrypt.get());
        if wanted.1 && self.must_pick() {
            return Some("Choose OpenPGP or S/MIME above.");
        }
        self.sender.with(|sender| {
            self.keys
                .with(|keys| block(wanted, sender.as_ref(), keys.as_deref()))
        })
    }

    /// The account's key problem, while it keeps a message asked to be signed or encrypted
    /// from being sent.
    fn problem(self) -> Option<String> {
        let wanted = (self.sign.get(), self.encrypt.get());
        self.sender.with(|sender| {
            let sender = sender.as_ref()?;
            blocked_by_key(wanted, sender)
                .then(|| sender.problem.clone())
                .flatten()
        })
    }
}

/// Whether the scheme switch is shown for `choice`: only while both schemes are usable for
/// the message; not while the choice is still loading.
fn is_switchable(choice: Option<&SchemeChoice>) -> bool {
    matches!(
        choice,
        Some(
            SchemeChoice::Use {
                switchable: true,
                ..
            } | SchemeChoice::Ask { .. }
        )
    )
}

/// Whether the check numbered `request` is still the newest one; an older one belongs to an
/// account that is no longer selected and must not show its result.
fn is_latest_request(request: u32, latest: u32) -> bool {
    request == latest
}

/// The Sign and Encrypt toggles once the account's key state is known: what was asked for
/// plus the account's encryption default (unless the user `declined` it) and, for a
/// `new_message`, its signing default. A key problem turns nothing off.
fn toggles_once_loaded(
    (sign, encrypt): (bool, bool),
    crypto: &SenderCrypto,
    new_message: bool,
    declined: bool,
) -> (bool, bool) {
    (
        sign || (new_message && crypto.sign_by_default),
        encrypt || (!declined && crypto.encrypt_by_default),
    )
}

/// Why the message cannot be sent yet; `None` lets it go. Nothing goes while the account's
/// key and defaults are loading: until then, the toggles may still turn on.
fn block(
    (sign, encrypt): (bool, bool),
    sender: Option<&SenderCrypto>,
    keys: Option<&[RecipientKeyStatus]>,
) -> Option<&'static str> {
    let Some(sender) = sender else {
        return Some("Checking your key…");
    };
    if blocked_by_key((sign, encrypt), sender) {
        return Some(match sender.scheme {
            _ if sender.no_own_key => "Signing needs your own key, see above.",
            ProtectionScheme::OpenPgp => "OpenPGP is not available, see above.",
            ProtectionScheme::Smime => "S/MIME is not available, see above.",
        });
    }
    match keys {
        _ if !encrypt => None,
        None => Some("Looking up the recipients' keys…"),
        Some(keys) if keys.iter().any(|status| !is_ready(&status.state)) => {
            Some("Settle the keys above to send.")
        }
        Some(_) => None,
    }
}

/// Whether the account's key keeps Sign and Encrypt as asked for from working. Signing needs
/// the own key; encrypting works without one (to the recipients only), but not with any
/// other problem (no gpg, several keys, a configured key missing).
fn blocked_by_key((sign, encrypt): (bool, bool), sender: &SenderCrypto) -> bool {
    (sign && sender.problem.is_some()) || (encrypt && !can_encrypt(sender))
}

/// Whether the account's key state allows encrypting at all.
fn can_encrypt(sender: &SenderCrypto) -> bool {
    sender.problem.is_none() || sender.no_own_key
}

fn is_ready(state: &RecipientKeyState) -> bool {
    matches!(state, RecipientKeyState::Ready { .. })
}

/// The Sign and Encrypt toggles of the compose footer, after the scheme switch while both
/// schemes are usable for the message.
#[component]
pub(crate) fn ProtectionToggles(protection: Protection) -> impl IntoView {
    view! {
        <div class="protection-toggles" role="group" aria-label="Signing and encryption">
            <Show when=move || protection.switchable()>
                <SchemeSwitch protection />
            </Show>
            <SignToggle protection />
            <EncryptToggle protection />
        </div>
    }
}

/// Whether a toggle that is `on` cannot be used, and its tooltip, given `able`: whether the
/// account's key allows it. With a key problem a toggle cannot be turned on, but one that is
/// on can be turned off: that is the user's explicit choice to send without.
fn toggle_state(
    sender: Option<&SenderCrypto>,
    able: fn(&SenderCrypto) -> bool,
    on: bool,
    what: &str,
) -> (bool, String) {
    let Some(sender) = sender else {
        return (true, what.to_owned());
    };
    match &sender.problem {
        Some(_) if able(sender) => (false, what.to_owned()),
        Some(_) if on => (false, "Not available; turn off to send without".to_owned()),
        Some(problem) => (true, format!("Not available: {problem}")),
        None => (false, what.to_owned()),
    }
}

#[component]
fn SignToggle(protection: Protection) -> impl IntoView {
    let what = move || match protection.scheme.get() {
        ProtectionScheme::OpenPgp => "Sign with your OpenPGP key",
        ProtectionScheme::Smime => "Sign with your S/MIME certificate",
    };
    let state = move || {
        let on = protection.sign.get();
        protection
            .sender
            .with(|sender| toggle_state(sender.as_ref(), |_| false, on, what()))
    };
    view! {
        <button
            type="button"
            class="toggle-chip sign"
            aria-pressed=move || protection.sign.get().to_string()
            disabled=move || state().0
            data-tooltip=move || state().1
            on:click=move |_| protection.sign.update(|sign| *sign = !*sign)
        >
            <Icon icon=icondata::LuSignature />
            "Sign"
        </button>
    }
}

#[component]
fn EncryptToggle(protection: Protection) -> impl IntoView {
    let what = move || {
        if protection.no_own_key() {
            "Encrypt for every recipient (not for you: you have no own key)"
        } else {
            "Encrypt for every recipient and you"
        }
    };
    let state = move || {
        let on = protection.encrypt.get();
        protection
            .sender
            .with(|sender| toggle_state(sender.as_ref(), can_encrypt, on, what()))
    };
    view! {
        <button
            type="button"
            class="toggle-chip encrypt"
            aria-pressed=move || protection.encrypt.get().to_string()
            disabled=move || state().0
            data-tooltip=move || state().1
            on:click=move |_| protection.toggle_encryption()
        >
            {move || if protection.encrypt.get() {
                view! { <Icon icon=icondata::LuLock /> }
            } else {
                view! { <Icon icon=icondata::LuLockOpen /> }
            }}
            "Encrypt"
        </button>
    }
}

/// `OpenPGP` or S/MIME: follows the recipients' keys until the user picks one.
#[component]
fn SchemeSwitch(protection: Protection) -> impl IntoView {
    let automatic = move || {
        !protection.scheme_picked.get()
            && protection.choice.with(|choice| {
                matches!(
                    choice,
                    Some(SchemeChoice::Use {
                        automatic: true,
                        ..
                    })
                )
            })
    };
    let option = move |scheme: ProtectionScheme| {
        let tooltip = move || {
            let selected = protection.scheme.get() == scheme;
            match scheme {
                _ if selected && automatic() => {
                    format!(
                        "{}: chosen because the recipients' keys are {}",
                        scheme.label(),
                        scheme.label()
                    )
                }
                ProtectionScheme::OpenPgp => {
                    "OpenPGP (PGP/MIME): keys you verify yourself".to_owned()
                }
                ProtectionScheme::Smime => "S/MIME: certificates issued by a CA".to_owned(),
            }
        };
        view! {
            <button
                type="button"
                aria-pressed=move || (protection.scheme.get() == scheme).to_string()
                data-tooltip=tooltip
                on:click=move |_| protection.pick(scheme)
            >
                {scheme.label()}
            </button>
        }
    };
    view! {
        <div class="segmented scheme-switch" class:automatic=automatic role="group" aria-label="Scheme">
            {option(ProtectionScheme::OpenPgp)}
            {option(ProtectionScheme::Smime)}
        </div>
    }
}

/// What picking one scheme for recipients of both kinds means.
const SCHEME_QUESTION_HINT: &str = "A message is encrypted with one of them; the other \
                                    recipients cannot read it. Choose one, or send two messages.";

/// Recipients that only have an `OpenPGP` key and others that only have an S/MIME certificate:
/// one message cannot be both, so the user picks (the others cannot read it).
#[component]
fn SchemeQuestion(protection: Protection) -> impl IntoView {
    let question = move || {
        if !protection.encrypt.get() || !protection.must_pick() {
            return None;
        }
        let Some(SchemeChoice::Ask {
            openpgp_only,
            smime_only,
        }) = protection.choice.get()
        else {
            return None;
        };
        Some(view! {
            <div class="banner scheme-question" role="alert">
                <Icon icon=icondata::LuSplit />
                <div class="banner-text">
                    <strong>"The recipients use different encryption"</strong>
                    <p>{format!("OpenPGP key only: {}.", openpgp_only.join(", "))}</p>
                    <p>{format!("S/MIME certificate only: {}.", smime_only.join(", "))}</p>
                    <p>{SCHEME_QUESTION_HINT}</p>
                    <div class="banner-actions">
                        <button type="button" class="small" on:click=move |_| protection.pick(ProtectionScheme::OpenPgp)>
                            "Use OpenPGP"
                        </button>
                        <button type="button" class="small" on:click=move |_| protection.pick(ProtectionScheme::Smime)>
                            "Use S/MIME"
                        </button>
                    </div>
                </div>
            </div>
        })
    };
    view! { {question} }
}

/// "key" or "certificate".
fn noun(scheme: ProtectionScheme) -> &'static str {
    match scheme {
        ProtectionScheme::OpenPgp => "key",
        ProtectionScheme::Smime => "certificate",
    }
}

/// The recipients' keys while encryption is on, with the dialog for keys that need the user.
#[component]
pub(crate) fn RecipientKeys(protection: Protection, has_bcc: Signal<bool>) -> impl IntoView {
    let scheme = move || protection.scheme.get();
    let bcc_hint = move || match scheme() {
        ProtectionScheme::OpenPgp => {
            "Bcc recipients are encrypted to anonymously: the others can \
                                      see that hidden recipients exist, but not who they are."
        }
        ProtectionScheme::Smime => {
            "Each Bcc recipient gets a copy of their own, encrypted only to \
                                    them: the others cannot tell that it exists."
        }
    };
    let readers = move || {
        let scheme = scheme();
        if protection.no_own_key() {
            format!(
                "{} · encrypted for these {}s only",
                scheme.label(),
                noun(scheme)
            )
        } else {
            format!(
                "{} · encrypted for these {}s and yours",
                scheme.label(),
                noun(scheme)
            )
        }
    };
    view! {
        <SchemeQuestion protection />
        <ProtectionProblem protection />
        <NoOwnKeyNote protection />
        <AutocryptSuggestion protection />
        <Show when=move || {
            protection.encrypt.get() && protection.problem().is_none() && !protection.must_pick()
        }>
            <section class="recipient-keys" aria-label="Encryption keys">
                <header>
                    <Icon icon=icondata::LuLock />
                    <span>{readers}</span>
                    <span class="spacer"></span>
                    <span class="hint">"The subject is encrypted too."</span>
                </header>
                <ul>
                    {move || match protection.keys.get() {
                        None => view! { <li class="key-row loading">"Looking up keys…"</li> }.into_any(),
                        Some(keys) => keys
                            .into_iter()
                            .map(|status| view! { <KeyRow status scheme=scheme() protection /> })
                            .collect_view()
                            .into_any(),
                    }}
                </ul>
                <Show when=move || has_bcc.get()>
                    <p class="hint">{bcc_hint}</p>
                </Show>
            </section>
        </Show>
        <KeyDialog protection />
    }
}

/// Encrypting without an own key: the user cannot read the message afterwards, and its drafts
/// are kept unencrypted.
#[component]
fn NoOwnKeyNote(protection: Protection) -> impl IntoView {
    move || {
        (protection.encrypt.get() && protection.no_own_key()).then(|| {
            let own = match protection.scheme.get() {
                ProtectionScheme::OpenPgp => "OpenPGP key",
                ProtectionScheme::Smime => "S/MIME certificate",
            };
            view! {
                <div class="banner warning no-own-key" role="note">
                    <Icon icon=icondata::LuEyeOff />
                    <div class="banner-text">
                        <strong>"You will not be able to read this message"</strong>
                        <p>{format!("You have no own {own}, so it is encrypted for the \
                                     recipients only: your copy in Sent is unreadable to you too.")}</p>
                        <p>"Its draft is saved unencrypted; the message is encrypted when you send it."</p>
                    </div>
                </div>
            }
        })
    }
}

/// Says why a message asked to be signed or encrypted cannot be, and how to send it anyway.
/// Without an own key, only Sign is in the way: encrypting works.
#[component]
fn ProtectionProblem(protection: Protection) -> impl IntoView {
    let wanted = move || match (
        protection.sign.get(),
        protection.encrypt.get() && !protection.no_own_key(),
    ) {
        (true, true) => ("signed and encrypted", "Sign and Encrypt"),
        (_, true) => ("encrypted", "Encrypt"),
        _ => ("signed", "Sign"),
    };
    view! {
        {move || protection.problem().map(|problem| {
            let (what, toggles) = wanted();
            view! {
                <div class="banner error protection-problem" role="alert">
                    <Icon icon=icondata::LuShieldAlert />
                    <div class="banner-text">
                        <strong>{format!("This message cannot be {what}")}</strong>
                        <p>{problem}</p>
                        <p>{format!("It is not sent as long as {toggles} is on. Turn it off below \
                                     only if the message may go out unprotected.")}</p>
                    </div>
                </div>
            }
        })}
    }
}

/// One recipient: address, key state and the action that settles it.
#[component]
fn KeyRow(
    status: RecipientKeyStatus,
    scheme: ProtectionScheme,
    protection: Protection,
) -> impl IntoView {
    let (class, icon, label, detail, action) = describe(&status.state, scheme);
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

fn describe(state: &RecipientKeyState, scheme: ProtectionScheme) -> RowParts {
    let smime = scheme == ProtectionScheme::Smime;
    let pick = |openpgp, certificate| if smime { certificate } else { openpgp };
    match state {
        // An S/MIME certificate is only offered with a chain to a trusted CA.
        RecipientKeyState::Ready { key } if key.verified || smime => (
            "ready verified",
            icondata::LuShieldCheck,
            pick("Verified key", "Valid certificate"),
            Some(short_fingerprint(&key.fingerprint)),
            None,
        ),
        RecipientKeyState::Ready { key } => (
            "ready unverified",
            icondata::LuShieldAlert,
            match key.source {
                KeySource::Keyring => "Unverified key",
                KeySource::Autocrypt => "Autocrypt key · not verified",
                KeySource::Gossip => "Key from a group mail · not verified",
            },
            Some(short_fingerprint(&key.fingerprint)),
            None,
        ),
        RecipientKeyState::Changed { .. } => (
            "changed",
            icondata::LuTriangleAlert,
            pick("Key changed", "Certificate changed"),
            None,
            Some("Review"),
        ),
        RecipientKeyState::Ambiguous { candidates } => (
            "ambiguous",
            icondata::LuKeyRound,
            match (candidates.len(), smime) {
                (2, false) => "Two keys",
                (_, false) => "Several keys",
                (2, true) => "Two certificates",
                (_, true) => "Several certificates",
            },
            None,
            Some("Choose"),
        ),
        RecipientKeyState::Missing => (
            "missing",
            icondata::LuKeyRound,
            pick("No key", "No certificate"),
            None,
            Some(pick("Look up", "How to get it")),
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
                let smime = protection.scheme.get_untracked() == ProtectionScheme::Smime;
                match status.state {
                    RecipientKeyState::Changed { pinned, pinned_still_usable, candidate } => view! {
                        <ChangedKey address pinned pinned_still_usable candidate protection />
                    }.into_any(),
                    RecipientKeyState::Ambiguous { candidates } => view! {
                        <ChooseKey address candidates protection />
                    }.into_any(),
                    RecipientKeyState::Missing if smime => {
                        view! { <NoCertificate address protection /> }.into_any()
                    }
                    RecipientKeyState::Missing => view! { <FindKey address protection /> }.into_any(),
                    RecipientKeyState::Ready { .. } => ().into_any(),
                }
            })}
        </Modal>
    }
}

/// Pins `fingerprint` for `address`, closes the dialog and looks the keys up again.
fn use_key(ui: Ui, protection: Protection, address: String, fingerprint: String, import: bool) {
    let scheme = protection.scheme.get_untracked();
    leptos::task::spawn_local(async move {
        let result = if import {
            api::import_recipient_key(&address, &fingerprint).await
        } else {
            api::pin_recipient_key(scheme, &address, &fingerprint).await
        };
        if ui.report(result).is_some() {
            ui.notify(
                NoticeKind::Success,
                format!(
                    "Hermod now encrypts to this {} for {address}.",
                    noun(scheme)
                ),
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
    let thing = noun(protection.scheme.get_untracked());
    let advice = match protection.scheme.get_untracked() {
        ProtectionScheme::OpenPgp => {
            "A new key can mean that the recipient replaced theirs — or \
             that someone wants to read your mail. Compare the new fingerprint with the recipient \
             (in person or by phone) before you trust it."
        }
        ProtectionScheme::Smime => {
            "A new certificate usually means a renewal — but a CA you \
             trust may also have issued one to someone else. Compare the new fingerprint with the \
             recipient (in person or by phone) before you trust it."
        }
    };
    view! {
        <div class="dialog-body">
            <DialogHeader
                icon=icondata::LuTriangleAlert
                title=format!("The {thing} of {address} changed")
                text=if thing == "key" {
                    "Hermod encrypted to another key for this address before."
                } else {
                    "Hermod encrypted to another certificate for this address before."
                }
                warning=true
            />
            <p class="dialog-text">{advice}</p>
            <div class="key-compare">
                <div class="key-card old">
                    <span class="key-card-label">"Used until now"</span>
                    <span class="fingerprint">{format::fingerprint(&pinned)}</span>
                    <span class="key-card-meta">{old_state}</span>
                </div>
                <KeyCard key=candidate label=if thing == "key" { "New key" } else { "New certificate" } />
            </div>
            <div class="dialog-actions">
                <button type="button" on:click=move |_| protection.reviewing.set(None)>"Cancel"</button>
                <button
                    type="button"
                    class="primary"
                    on:click=move |_| use_key(ui, protection, target.get_value(), fingerprint.get_value(), false)
                >
                    {format!("Trust the new {thing}")}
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
                {source_badge(key.source)}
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

/// Where a key came from, if not the keyring: Autocrypt keys are taken from mail headers and
/// never verified.
fn source_badge(source: KeySource) -> Option<impl IntoView> {
    let (label, tooltip) = match source {
        KeySource::Keyring => return None,
        KeySource::Autocrypt => (
            "Autocrypt",
            "Taken from the Autocrypt header of their mail; not in your keyring",
        ),
        KeySource::Gossip => (
            "Autocrypt gossip",
            "Passed on in a group mail by someone else; not in your keyring",
        ),
    };
    Some(
        view! { <span class="badge source" title=tooltip><Icon icon=icondata::LuMailCheck />{label}</span> },
    )
}

/// Autocrypt's recommendation, as a suggestion the user may follow with one click. Encryption
/// is never switched on (or off) by it.
#[component]
fn AutocryptSuggestion(protection: Protection) -> impl IntoView {
    move || {
        if protection.scheme.get() != ProtectionScheme::OpenPgp || protection.must_pick() {
            return None;
        }
        let advice = protection.autocrypt.get()?;
        let encrypting = protection.encrypt.get();
        let (class, icon, title, text, offer) =
            suggestion(advice.recommendation, &advice.uncertain, encrypting)?;
        Some(view! {
            <div class=format!("banner autocrypt-suggestion {class}") role="note">
                <Icon icon />
                <div class="banner-text">
                    <strong>{title}</strong>
                    <p>{text}</p>
                </div>
                {offer.then(|| view! {
                    <button
                        type="button"
                        class="primary small"
                        on:click=move |_| protection.encrypt.set(true)
                    >
                        <Icon icon=icondata::LuLock />
                        "Encrypt"
                    </button>
                })}
            </div>
        })
    }
}

type Suggestion = (&'static str, IconData, &'static str, String, bool);

/// What to say about `recommendation` while encryption is `encrypting`; `None`: nothing.
fn suggestion(
    recommendation: AutocryptRecommendation,
    uncertain: &[String],
    encrypting: bool,
) -> Option<Suggestion> {
    match (recommendation, encrypting) {
        (AutocryptRecommendation::Encrypt, false) => Some((
            "",
            icondata::LuShieldCheck,
            "Everyone here prefers encrypted mail",
            "All recipients asked for encryption through Autocrypt, and you did too.".to_owned(),
            true,
        )),
        (AutocryptRecommendation::Available, false) => Some((
            "subtle",
            icondata::LuLockOpen,
            "This message could be encrypted",
            "Every recipient has a key.".to_owned(),
            true,
        )),
        (AutocryptRecommendation::Discourage, true) => Some((
            "caution",
            icondata::LuTriangleAlert,
            "Some recipients may not be able to read it",
            format!(
                "The key of {} was not seen in their own mail for a while, or only passed on \
                 by others.",
                uncertain.join(", ")
            ),
            false,
        )),
        _ => None,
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

/// S/MIME has no lookup by address: certificates come with signed mail or as files.
#[component]
fn NoCertificate(address: String, protection: Protection) -> impl IntoView {
    view! {
        <div class="dialog-body">
            <DialogHeader
                icon=icondata::LuKeyRound
                title=format!("No certificate for {address}")
                text="Without the recipient's S/MIME certificate, Hermod cannot encrypt to them."
            />
            <ol class="dialog-steps">
                <li>"Ask them for a signed message: once its signature is verified, Hermod uses \
                     the certificate that came with it."</li>
                <li>"Or import their certificate file: "<code>"hermod-cli smime import cert.pem"</code></li>
                <li>"Only certificates issued by a CA you trust can be used."</li>
            </ol>
            <div class="dialog-actions">
                <button
                    type="button"
                    on:click=move |_| {
                        protection.reviewing.set(None);
                        protection.refresh_keys();
                    }
                >
                    <Icon icon=icondata::LuRefreshCw />
                    "Check again"
                </button>
                <button type="button" class="primary" on:click=move |_| protection.reviewing.set(None)>"Close"</button>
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scheme_question_reads_as_one_sentence() {
        assert!(!SCHEME_QUESTION_HINT.contains("  "));
        assert!(SCHEME_QUESTION_HINT.contains("cannot read it."));
    }

    fn broken() -> SenderCrypto {
        SenderCrypto {
            problem: Some("several secret keys".to_owned()),
            ..SenderCrypto::default()
        }
    }

    /// A reply to encrypted mail must not lose its encryption because the own key has a
    /// problem (two secret keys, gpg missing or slow): it stays on and blocks sending.
    #[test]
    fn a_key_problem_keeps_the_encryption_asked_for_and_blocks_sending() {
        for new_message in [false, true] {
            let toggles = toggles_once_loaded((false, true), &broken(), new_message, false);
            assert_eq!(toggles, (false, true));
        }
        assert!(block((false, true), Some(&broken()), Some(&[])).is_some());
        assert!(block((true, false), Some(&broken()), None).is_some());
        // Not known yet is not a licence to send either.
        assert!(block((false, true), None, Some(&[])).is_some());
        // Only the user turning both off lets the message go.
        assert_eq!(block((false, false), Some(&broken()), None), None);
    }

    fn keyless() -> SenderCrypto {
        SenderCrypto {
            problem: Some("no OpenPGP key with a secret key".to_owned()),
            no_own_key: true,
            ..SenderCrypto::default()
        }
    }

    /// Without an own key, Encrypt works (to the recipients only) and Sign does not; any
    /// other key problem stops both.
    #[test]
    fn without_an_own_key_only_encryption_works() {
        assert_eq!(block((false, true), Some(&keyless()), Some(&[])), None);
        assert!(block((true, true), Some(&keyless()), Some(&[])).is_some());
        assert!(block((true, false), Some(&keyless()), None).is_some());
        assert!(block((false, true), Some(&broken()), Some(&[])).is_some());
        let what = "Encrypt";
        assert!(!toggle_state(Some(&keyless()), can_encrypt, false, what).0);
        assert!(toggle_state(Some(&keyless()), |_| false, false, what).0);
        assert!(toggle_state(Some(&broken()), can_encrypt, false, what).0);
        // One that is on can always be turned off.
        assert!(!toggle_state(Some(&broken()), can_encrypt, true, what).0);
    }

    #[test]
    fn smime_rows_speak_of_certificates() {
        let missing = describe(&RecipientKeyState::Missing, ProtectionScheme::Smime);
        assert_eq!(
            (missing.2, missing.4),
            ("No certificate", Some("How to get it"))
        );
        let missing = describe(&RecipientKeyState::Missing, ProtectionScheme::OpenPgp);
        assert_eq!((missing.2, missing.4), ("No key", Some("Look up")));
        // Only chain-valid certificates are offered, so a ready one is valid.
        let ready = RecipientKeyState::Ready {
            key: RecipientKey {
                fingerprint: "AB".repeat(20),
                verified: false,
                created: None,
                source: hermod_protocol::KeySource::Keyring,
            },
        };
        assert_eq!(
            describe(&ready, ProtectionScheme::Smime).2,
            "Valid certificate"
        );
        assert_eq!(
            describe(&ready, ProtectionScheme::OpenPgp).2,
            "Unverified key"
        );
    }

    #[test]
    fn the_scheme_switch_shows_only_while_both_schemes_are_usable() {
        let use_scheme = |switchable| SchemeChoice::Use {
            scheme: ProtectionScheme::OpenPgp,
            automatic: true,
            switchable,
        };
        assert!(!is_switchable(None));
        assert!(!is_switchable(Some(&use_scheme(false))));
        assert!(is_switchable(Some(&use_scheme(true))));
        assert!(is_switchable(Some(&SchemeChoice::Ask {
            openpgp_only: vec!["bob@example.org".to_owned()],
            smime_only: vec!["alice@example.org".to_owned()],
        })));
    }

    #[test]
    fn only_the_newest_key_check_counts() {
        assert!(is_latest_request(3, 3));
        assert!(!is_latest_request(2, 3));
    }

    #[test]
    fn defaults_add_to_what_the_draft_asks_for() {
        let defaults = SenderCrypto {
            sign_by_default: true,
            ..SenderCrypto::default()
        };
        assert_eq!(
            toggles_once_loaded((false, true), &defaults, true, false),
            (true, true)
        );
        assert_eq!(
            toggles_once_loaded((false, true), &defaults, false, false),
            (false, true)
        );
        let ready = SenderCrypto::default();
        assert_eq!(block((true, false), Some(&ready), None), None);
        assert!(block((true, true), Some(&ready), None).is_some());
        assert_eq!(block((true, true), Some(&ready), Some(&[])), None);
    }

    /// Whenever the account or scheme changes (to one that encrypts by default), encryption
    /// turns on, also in a saved draft; only the user's own "off" keeps it off. Nothing is
    /// turned off.
    #[test]
    fn the_encryption_default_applies_unless_the_user_turned_it_off() {
        let encrypting = SenderCrypto {
            encrypt_by_default: true,
            ..SenderCrypto::default()
        };
        for new_message in [false, true] {
            assert_eq!(
                toggles_once_loaded((false, false), &encrypting, new_message, false),
                (false, true)
            );
            assert_eq!(
                toggles_once_loaded((false, false), &encrypting, new_message, true),
                (false, false)
            );
        }
        let plain = SenderCrypto::default();
        assert_eq!(
            toggles_once_loaded((true, true), &plain, true, false),
            (true, true)
        );
    }

    /// Send waits for the account's key and defaults, also with both toggles off: they may
    /// still turn on.
    #[test]
    fn nothing_is_sent_while_the_key_is_loading() {
        assert!(block((false, false), None, None).is_some());
        assert_eq!(
            block((false, false), Some(&SenderCrypto::default()), None),
            None
        );
    }

    #[test]
    fn autocrypt_only_suggests() {
        let offer = suggestion(AutocryptRecommendation::Encrypt, &[], false).expect("shown");
        assert!(offer.4);
        // Already encrypting, or nothing to say.
        assert!(suggestion(AutocryptRecommendation::Encrypt, &[], true).is_none());
        assert!(suggestion(AutocryptRecommendation::Disable, &[], false).is_none());
        let caution = suggestion(
            AutocryptRecommendation::Discourage,
            &["bob@example.org".to_owned()],
            true,
        )
        .expect("shown");
        assert!(!caution.4 && caution.3.contains("bob@example.org"));
    }
}
