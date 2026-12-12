//! Compose windows: every message is written in a window of its own (sending account,
//! recipients, subject, the Markdown text, an optional HTML alternative, attachments read in
//! the page from a file input, so no file system permission is needed).
//!
//! The draft saves itself a few seconds after typing stops and when the window closes, so
//! neither Escape nor the close button loses text; Discard asks first. The main window opens
//! compose windows through the backend ([`ComposeOpener`]); windows share no UI memory.

use crate::api;
use crate::compose_api;
use crate::format;
use crate::icon::Icon;
use crate::protection::{Protection, ProtectionToggles, RecipientKeys};
use crate::recipients::RecipientInput;
use crate::state::{NoticeKind, Ui};
use gloo_timers::future::TimeoutFuture;
use hermod_protocol::{
    AccountSummary, ComposeDraft, ComposeOpen, DraftAttachment, DraftOrigin, DraftSigned,
    EncryptionChoice, Signature, SignaturePosition, event,
};
use leptos::html;
use leptos::prelude::*;
use std::time::Duration;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

/// Waits this long after the last edit before the draft is saved.
const AUTOSAVE_DELAY: Duration = Duration::from_millis(2500);
/// How often a save or send waits for the save that runs.
const SAVE_POLL_MILLISECONDS: u32 = 50;

/// Whether this page is a compose window (and not the main window).
pub(crate) fn is_compose_window() -> bool {
    crate::tauri::window_label().is_some_and(|label| label.starts_with("compose-"))
}

/// In the main window: opens a compose window whenever a draft is put into `ui.compose` (a
/// new message, reply, forward, edit of refused mail or undone send).
#[component]
pub(crate) fn ComposeOpener() -> impl IntoView {
    let ui = expect_context::<Ui>();
    Effect::new(move |_| {
        let Some(draft) = ui.compose.get() else {
            return;
        };
        ui.compose.set(None);
        leptos::task::spawn_local(async move {
            let open = ComposeOpen::New(Box::new(draft));
            ui.report(compose_api::open_compose(&open).await);
        });
    });
}

/// In the main window: listens for drafts saved elsewhere and mail queued in a compose window.
pub(crate) async fn listen(ui: Ui) -> Result<(), String> {
    crate::tauri::listen(event::DRAFTS_CHANGED, move |(): ()| {
        ui.drafts_revision.update(|revision| *revision += 1);
    })
    .await?;
    crate::tauri::listen(event::FAILED_MAIL_CHANGED, move |(): ()| {
        leptos::task::spawn_local(ui.load_failed_mail());
    })
    .await?;
    crate::tauri::listen(event::MAIL_QUEUED, move |action: i64| {
        crate::triage::sent(ui, action);
        // An edit of refused mail replaced it.
        leptos::task::spawn_local(ui.load_failed_mail());
    })
    .await
}

/// When a compose window saves: after a quiet spell, and on close. Counts edits; a save takes
/// the count it saved, so edits made while it runs are saved by the next one.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Autosave {
    edits: u64,
    saved: u64,
    saving: Option<u64>,
}

impl Autosave {
    /// Counts an edit; returns its ticket for the delay timer.
    pub(crate) fn edit(&mut self) -> u64 {
        self.edits += 1;
        self.edits
    }

    /// Whether nothing was edited since the edit of `ticket`: its timer saves.
    pub(crate) fn is_quiet(&self, ticket: u64) -> bool {
        self.edits == ticket
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.edits != self.saved
    }

    pub(crate) fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    /// Starts a save of what is there now; None if it is saved already or a save runs.
    pub(crate) fn start(&mut self) -> Option<u64> {
        if !self.is_dirty() || self.is_saving() {
            return None;
        }
        self.saving = Some(self.edits);
        self.saving
    }

    /// The running save ended; a failed one leaves the edits unsaved.
    pub(crate) fn finish(&mut self, saved: bool) {
        if let Some(edits) = self.saving.take()
            && saved
        {
            self.saved = edits;
        }
    }
}

/// Whether Discard asks first: when a saved draft or typed text would be lost.
pub(crate) fn discard_asks(saved: Option<i64>, has_content: bool) -> bool {
    saved.is_some() || has_content
}

/// `Name <address>` of the account's sender, or the address alone.
pub(crate) fn identity(account: &AccountSummary) -> Option<String> {
    let address = account.sender.as_deref()?;
    Some(match account.sender_name.as_deref() {
        Some(name) => format!("{name} <{address}>"),
        None => address.to_owned(),
    })
}

/// The From choices of an account: option value, label, account, address and whether it is
/// the default; its identities, or its sender alone.
fn sending_choices(
    account: &AccountSummary,
    several_accounts: bool,
) -> Vec<(String, String, String, String, bool)> {
    let Some(sender) = account.sender.as_deref() else {
        return Vec::new();
    };
    let suffix = |label: String| {
        if several_accounts {
            format!("{label} · {}", account.id)
        } else {
            label
        }
    };
    if account.identities.is_empty() {
        let label = identity(account).unwrap_or_else(|| sender.to_owned());
        return vec![(
            from_value(&account.id, sender),
            suffix(label),
            account.id.clone(),
            sender.to_owned(),
            true,
        )];
    }
    account
        .identities
        .iter()
        .map(|identity| {
            (
                from_value(&account.id, &identity.email),
                suffix(identity.label()),
                account.id.clone(),
                identity.email.clone(),
                identity.default,
            )
        })
        .collect()
}

/// A From option's value: the account and the address.
fn from_value(account: &str, email: &str) -> String {
    format!("{account}\u{1f}{email}")
}

/// The account and address of a From option's value.
fn split_from(value: &str) -> (String, Option<String>) {
    match value.split_once('\u{1f}') {
        Some((account, email)) => (account.to_owned(), Some(email.to_owned())),
        None => (value.to_owned(), None),
    }
}

/// The signature a compose window's text carries: the identity's default until the user picks
/// one in the picker, which then stays when the From address changes. Its block is followed
/// through the user's edits; once they remove or edit it, picking one puts a new block in and
/// leaves every other text (a forwarded copy of the same signature too) alone.
#[derive(Clone, Copy)]
struct ComposeSignature {
    /// The signatures offered, and where one goes in an answer without one.
    offered: StoredValue<(Vec<Signature>, SignaturePosition)>,
    /// The id of the signature in the text; None: none.
    current: RwSignal<Option<String>>,
    by_hand: StoredValue<bool>,
    /// Where the block of `current` is in the text.
    own: StoredValue<crate::signatures::OwnSignature>,
    /// The draft answers or forwards mail: the identities' reply signatures apply.
    answering: bool,
}

impl ComposeSignature {
    /// New mail gets the signature of the identity it is from; a fresh answer starts with it
    /// (signed by the backend); a saved draft keeps the block it saved as the user's own;
    /// other text keeps the one it surely carries (none if the block might be the forwarded
    /// mail's own, which is left alone), as picked by hand if it is not the identity's
    /// default.
    fn start(ui: Ui, draft: &mut ComposeDraft) -> Self {
        let answering = draft.original.is_some() || draft.in_reply_to.is_some();
        let (offered, default) = ui.accounts.with_untracked(|accounts| {
            (
                crate::signatures::offered(accounts),
                crate::signatures::default_signature(
                    accounts,
                    &draft.account,
                    draft.from.as_deref(),
                    answering,
                ),
            )
        });
        let (current, by_hand, own) = crate::signatures::opening(draft, &offered, default);
        Self {
            offered: StoredValue::new(offered),
            current: RwSignal::new(current),
            by_hand: StoredValue::new(by_hand),
            own: StoredValue::new(own),
            answering,
        }
    }

    /// Follows an edit of the text: once the user removed or edited the block, the text has
    /// no signature, and a change of From does not put one back.
    fn observe(self, body: &str) {
        let lost = self.own.try_update_value(|own| own.follow(body));
        if lost == Some(true) {
            self.by_hand.set_value(true);
            self.current.set(None);
        }
    }

    /// What the saved draft keeps of the block in `body`.
    fn signed(self, body: &str) -> DraftSigned {
        self.observe(body);
        self.own.with_value(crate::signatures::OwnSignature::signed)
    }

    /// Puts signature `new` in place of the current one.
    fn switch_to(self, body: RwSignal<String>, new: Option<String>) {
        body.with_untracked(|text| self.observe(text));
        if self.current.get_untracked() == new {
            return;
        }
        let switched = self.offered.with_value(|(signatures, position)| {
            let text = crate::signatures::text_of(signatures, new.as_deref());
            body.with_untracked(|body| {
                self.own
                    .try_update_value(|own| own.switch(body, text, *position))
            })
        });
        if let Some(switched) = switched {
            body.set(switched);
        }
        self.current.set(new);
    }

    /// The user picked a signature: it stays, whatever From becomes.
    fn pick(self, body: RwSignal<String>, id: Option<String>) {
        self.by_hand.set_value(true);
        self.switch_to(body, id);
    }

    /// From changed to `from` of `account`: its default signature, unless one was picked.
    fn follow_identity(self, ui: Ui, body: RwSignal<String>, account: &str, from: Option<&str>) {
        body.with_untracked(|text| self.observe(text));
        if self.by_hand.get_value() {
            return;
        }
        let default = ui.accounts.with_untracked(|accounts| {
            crate::signatures::default_signature(accounts, account, from, self.answering)
        });
        self.switch_to(body, default);
    }
}

/// The compose footer's signature picker; none without signatures.
#[component]
fn SignaturePicker(signature: ComposeSignature, body: RwSignal<String>) -> impl IntoView {
    let signatures = signature
        .offered
        .with_value(|(signatures, _)| signatures.clone());
    (!signatures.is_empty()).then(|| {
        let options = signatures
            .into_iter()
            .map(|offered| {
                let id = offered.id.clone();
                let selected = move || signature.current.with(|c| c.as_deref() == Some(id.as_str()));
                view! { <option value=offered.id selected=selected>{offered.name}</option> }
            })
            .collect_view();
        view! {
            <label class="compose-signature" data-tooltip="Signature">
                <Icon icon=icondata::LuSignature />
                <select
                    aria-label="Signature"
                    on:change=move |event| {
                        let value = event_target_value(&event);
                        signature.pick(body, (!value.is_empty()).then_some(value));
                    }
                >
                    <option value="" selected=move || signature.current.with(Option::is_none)>"No signature"</option>
                    {options}
                </select>
            </label>
        }
    })
}

/// What the save indicator shows.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SaveStatus {
    Unsaved,
    Saving,
    Saved,
    Failed(String),
}

/// The page of a compose window.
#[component]
pub(crate) fn ComposeApp() -> impl IntoView {
    let ui = Ui::new();
    provide_context(ui);
    let start = RwSignal::new(None::<Result<ComposeDraft, String>>);
    let close_requests = RwSignal::new(0_u32);
    leptos::task::spawn_local(async move {
        // The user closes the window: the backend asks through this channel, which reaches
        // this page alone (the page may not listen to events).
        let closing = crate::tauri::channel(move || {
            if matches!(start.get_untracked(), Some(Ok(_))) {
                close_requests.update(|count| *count += 1);
            } else {
                leptos::task::spawn_local(close_window());
            }
        });
        if let Some(accounts) = ui.report(api::list_accounts().await) {
            ui.accounts.set(accounts);
        }
        let started = match closing {
            Ok(closing) => compose_api::compose_start(&closing).await,
            Err(message) => Err(message),
        };
        start.set(Some(started));
        crate::demo::in_compose_window().await;
    });
    view! {
        <div class="compose-app">
            {move || match start.get() {
                None => view! {
                    <div class="compose-state" aria-busy="true">
                        <span class="compose-spinner"></span>
                        "Opening…"
                    </div>
                }
                    .into_any(),
                Some(Ok(draft)) => view! { <ComposeForm draft close_requests /> }.into_any(),
                Some(Err(message)) => view! {
                    <div class="compose-state" role="alert">
                        <Icon icon=icondata::LuCircleAlert />
                        <p>{format!("This message could not be opened: {message}")}</p>
                        <button class="primary" on:click=move |_| leptos::task::spawn_local(close_window())>
                            "Close"
                        </button>
                    </div>
                }
                    .into_any(),
            }}
            <crate::toasts::Toasts />
        </div>
    }
}

async fn close_window() {
    // A window that does not close stays usable.
    let _ = compose_api::close_compose(true).await;
}

/// In-Reply-To, References, the original and the refused mail a draft edits.
type Thread = (
    Option<String>,
    Vec<String>,
    Option<DraftOrigin>,
    Option<i64>,
);

/// The fields of the form, the saved draft and how it saves.
#[derive(Clone, Copy)]
struct Form {
    account: RwSignal<String>,
    /// The identity's address; None: the account's default.
    from: RwSignal<Option<String>>,
    to: RwSignal<String>,
    cc: RwSignal<String>,
    bcc: RwSignal<String>,
    subject: RwSignal<String>,
    body: RwSignal<String>,
    html_alternative: RwSignal<bool>,
    attachments: RwSignal<Vec<DraftAttachment>>,
    thread: StoredValue<Thread>,
    protection: Protection,
    /// The saved draft; None until the first save.
    saved: RwSignal<Option<i64>>,
    autosave: StoredValue<Autosave>,
    status: RwSignal<SaveStatus>,
    /// Sent, discarded or closed: nothing saves any more.
    finished: StoredValue<bool>,
    signature: ComposeSignature,
}

impl Form {
    fn new(draft: &ComposeDraft, protection: Protection, signature: ComposeSignature) -> Self {
        Self {
            account: RwSignal::new(draft.account.clone()),
            from: RwSignal::new(draft.from.clone()),
            to: RwSignal::new(draft.to.clone()),
            cc: RwSignal::new(draft.cc.clone()),
            bcc: RwSignal::new(draft.bcc.clone()),
            subject: RwSignal::new(draft.subject.clone()),
            body: RwSignal::new(draft.body_markdown.clone()),
            html_alternative: RwSignal::new(draft.html_alternative),
            attachments: RwSignal::new(draft.attachments.clone()),
            thread: StoredValue::new((
                draft.in_reply_to.clone(),
                draft.references.clone(),
                draft.original,
                draft.replaces_failed,
            )),
            protection,
            saved: RwSignal::new(draft.draft),
            autosave: StoredValue::new(Autosave::default()),
            status: RwSignal::new(if draft.draft.is_some() {
                SaveStatus::Saved
            } else {
                SaveStatus::Unsaved
            }),
            finished: StoredValue::new(false),
            signature,
        }
    }

    /// The draft as it is now.
    fn draft(self) -> ComposeDraft {
        let (in_reply_to, references, original, replaces_failed) = self.thread.get_value();
        ComposeDraft {
            account: self.account.get_untracked(),
            from: self.from.get_untracked(),
            to: self.to.get_untracked(),
            cc: self.cc.get_untracked(),
            bcc: self.bcc.get_untracked(),
            subject: self.subject.get_untracked(),
            body_markdown: self.body.get_untracked(),
            html_alternative: self.html_alternative.get_untracked(),
            in_reply_to,
            references,
            attachments: self.attachments.get_untracked(),
            original,
            replaces_failed,
            scheme: self.protection.scheme.get_untracked(),
            sign: self.protection.sign.get_untracked(),
            encrypt: self.protection.encrypt.get_untracked(),
            encryption_choice: EncryptionChoice::of(
                self.protection.unencrypted_chosen.get_untracked(),
            ),
            draft: self.saved.get_untracked(),
            signed: self.body.with_untracked(|body| self.signature.signed(body)),
        }
    }

    /// Tracks what the user types and picks.
    fn track_fields(self) {
        self.account.track();
        self.from.track();
        self.to.track();
        self.cc.track();
        self.bcc.track();
        self.subject.track();
        self.body.track();
        self.html_alternative.track();
        self.attachments.track();
    }

    fn has_content(self) -> bool {
        let filled = |field: RwSignal<String>| field.with_untracked(|text| !text.trim().is_empty());
        [self.to, self.cc, self.bcc, self.subject, self.body]
            .into_iter()
            .any(filled)
            || self
                .attachments
                .with_untracked(|attached| !attached.is_empty())
    }

    /// The draft answers or forwards encrypted mail.
    fn answers_encrypted(self) -> bool {
        self.thread
            .with_value(|(_, _, original, _)| original.is_some_and(|origin| origin.encrypted))
    }

    /// Counts an edit; the draft saves once typing pauses.
    fn edited(self) {
        if self.finished.get_value() {
            return;
        }
        let ticket = self
            .autosave
            .try_update_value(Autosave::edit)
            .unwrap_or_default();
        self.status.set(SaveStatus::Unsaved);
        set_timeout(
            move || {
                if self
                    .autosave
                    .with_value(|autosave| autosave.is_quiet(ticket))
                {
                    leptos::task::spawn_local(async move {
                        // Shown by the indicator.
                        let _ = self.save().await;
                    });
                }
            },
            AUTOSAVE_DELAY,
        );
    }

    async fn wait_for_save(self) {
        while self.autosave.with_value(Autosave::is_saving) {
            TimeoutFuture::new(SAVE_POLL_MILLISECONDS).await;
        }
    }

    /// Saves the edits not saved yet (after the save that runs). An empty new message is not
    /// kept.
    async fn save(self) -> Result<(), String> {
        self.wait_for_save().await;
        if self.finished.get_value() {
            return Ok(());
        }
        let worth_keeping = self.saved.get_untracked().is_some() || self.has_content();
        if self
            .autosave
            .try_update_value(Autosave::start)
            .flatten()
            .is_none()
        {
            return Ok(());
        }
        if !worth_keeping || self.account.with_untracked(String::is_empty) {
            self.autosave.update_value(|autosave| autosave.finish(true));
            return Ok(());
        }
        self.status.set(SaveStatus::Saving);
        let result = compose_api::save_draft(&self.draft()).await;
        self.autosave
            .update_value(|autosave| autosave.finish(result.is_ok()));
        match result {
            Ok(saved) => {
                self.saved.set(Some(saved.draft));
                if !self.autosave.with_value(Autosave::is_dirty) {
                    self.status.set(SaveStatus::Saved);
                }
                Ok(())
            }
            Err(message) => {
                self.status.set(SaveStatus::Failed(message.clone()));
                Err(message)
            }
        }
    }

    /// Saves, then closes the window; if the draft cannot be saved, the window stays open
    /// and says why.
    async fn close(self) -> bool {
        if self.save().await.is_err() {
            // The next close comes here again.
            let _ = compose_api::close_compose(false).await;
            return false;
        }
        self.finished.set_value(true);
        close_window().await;
        true
    }

    /// Sends the message; the window closes once it is queued.
    async fn send(self) -> Result<(), String> {
        self.finished.set_value(true);
        self.wait_for_save().await;
        match compose_api::send_compose(&self.draft()).await {
            Ok(_) => {
                close_window().await;
                Ok(())
            }
            Err(message) => {
                self.finished.set_value(false);
                Err(message)
            }
        }
    }

    /// Deletes the saved draft and closes the window.
    async fn discard(self) -> Result<(), String> {
        self.finished.set_value(true);
        self.wait_for_save().await;
        if let Some(id) = self.saved.get_untracked()
            && let Err(message) = compose_api::discard_draft(id).await
        {
            self.finished.set_value(false);
            return Err(message);
        }
        close_window().await;
        Ok(())
    }
}

/// The protection of a new message follows the account's defaults (on top of what the draft
/// asks for) and the recipients' keys; a saved draft and an edit of refused mail keep their
/// signing, and get encryption unless the user turned it off.
fn protection_of(draft: &ComposeDraft) -> (Protection, bool) {
    let fresh = draft.replaces_failed.is_none() && draft.draft.is_none();
    (
        Protection::new(
            draft.scheme,
            !fresh,
            draft.sign,
            draft.encrypt,
            draft.encryption_choice,
        ),
        fresh,
    )
}

#[component]
fn ComposeForm(mut draft: ComposeDraft, close_requests: RwSignal<u32>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let (protection, fresh) = protection_of(&draft);
    let signature = ComposeSignature::start(ui, &mut draft);
    let form = Form::new(&draft, protection, signature);
    // Every edit of the text moves or loses the signature block.
    Effect::new(move |_| form.body.with(|body| signature.observe(body)));
    let account = form.account;
    let choose_from = move |event: leptos::ev::Event| {
        let (chosen_account, chosen) = split_from(&event_target_value(&event));
        signature.follow_identity(ui, form.body, &chosen_account, chosen.as_deref());
        form.from.set(chosen);
        account.set(chosen_account);
    };
    // Again on every change of account or scheme: the defaults are those of the new one.
    Effect::new(move |_| {
        protection.scheme.track();
        protection.load_sender(account.get(), fresh);
    });
    let address_lists = move || {
        vec![
            form.to.get_untracked(),
            form.cc.get_untracked(),
            form.bcc.get_untracked(),
        ]
    };
    protection.watch_scheme(move || account.get(), address_lists);
    protection.watch_keys(move || account.get(), address_lists);
    protection.watch_autocrypt(move || account.get(), address_lists);
    watch_edits(&form);
    Effect::new(move |_| {
        let title = form.subject.get();
        leptos::task::spawn_local(async move {
            // The title is a nicety; the window works without it.
            let _ = compose_api::compose_title(&title).await;
        });
    });
    let error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let confirming = RwSignal::new(false);
    let close_failed = RwSignal::new(false);
    Effect::new(move |previous: Option<u32>| {
        let count = close_requests.get();
        if previous.is_some_and(|previous| previous != count) {
            leptos::task::spawn_local(async move { close_failed.set(!form.close().await) });
        }
        count
    });
    let form_ref = NodeRef::<html::Form>::new();
    handle_keys(&form, form_ref, confirming, close_failed);
    let subject_ref = NodeRef::<html::Input>::new();
    let no_subject = NoSubject::new();
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        if busy.get_untracked() || protection.blocked().is_some() {
            return;
        }
        if no_subject.stops(&form, subject_ref) {
            return;
        }
        busy.set(true);
        leptos::task::spawn_local(async move {
            if let Err(message) = form.send().await {
                error.set(Some(message));
            }
            busy.set(false);
        });
    };
    let has_bcc = Signal::derive(move || !form.bcc.get().trim().is_empty());
    let addresses_changed = Callback::new(move |()| protection.refresh_keys());
    let show_copies = RwSignal::new(!draft.cc.is_empty() || !draft.bcc.is_empty());
    let monospace = RwSignal::new(false);
    view! {
        <form class="compose compose-window" node_ref=form_ref on:submit=submit on:keydown=keep_enter_from_sending>
            <ComposeHeader form />
            <label class="compose-field">
                <span>"From"</span>
                <select on:change=choose_from>
                    <SendingAccounts selected=draft.account.clone() from=draft.from.clone() />
                </select>
            </label>
            <div class="compose-field">
                <label for="compose-to"><span>"To"</span></label>
                <RecipientInput
                    id="compose-to"
                    required=true
                    autofocus=draft.to.is_empty()
                    placeholder="Name or address"
                    value=form.to
                    on_change=addresses_changed
                />
                <Show when=move || !show_copies.get()>
                    <button type="button" class="ghost cc-toggle" on:click=move |_| show_copies.set(true)>
                        "Cc / Bcc"
                    </button>
                </Show>
            </div>
            <Show when=move || show_copies.get()>
                <div class="compose-field">
                    <label for="compose-cc"><span>"Cc"</span></label>
                    <RecipientInput id="compose-cc" value=form.cc on_change=addresses_changed />
                </div>
                <div class="compose-field">
                    <label for="compose-bcc"><span>"Bcc"</span></label>
                    <RecipientInput id="compose-bcc" value=form.bcc on_change=addresses_changed />
                </div>
            </Show>
            <label class="compose-field">
                <span>"Subject"</span>
                <input class="compose-subject" node_ref=subject_ref bind:value=form.subject />
            </label>
            <label class="visually-hidden" for="compose-text">"Message (Markdown)"</label>
            <textarea
                id="compose-text"
                class="compose-text"
                class:monospace=monospace
                autofocus=!draft.to.is_empty()
                placeholder="Write your message… Markdown works: **bold**, _italic_, lists and links."
                bind:value=form.body
            ></textarea>
            <AttachmentList attachments=form.attachments />
            <RecipientKeys protection has_bcc />
            <UnencryptedAnswerWarning form />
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
            <SaveFailure form close_failed />
            <NoSubjectQuestion form no_subject form_ref />
            <Show when=move || confirming.get()>
                <DiscardConfirmation form confirming error />
            </Show>
            <div class="compose-footer">
                <AttachButton attachments=form.attachments error />
                <SignaturePicker signature body=form.body />
                <button
                    type="button"
                    class="icon-button"
                    aria-label="Monospace editor"
                    data-tooltip="Monospace editor"
                    aria-pressed=move || monospace.get().to_string()
                    on:click=move |_| monospace.update(|on| *on = !*on)
                >
                    <Icon icon=icondata::LuType />
                </button>
                <label class="compose-option">
                    <input type="checkbox" bind:checked=form.html_alternative />
                    "Also send as HTML"
                </label>
                <span class="toolbar-divider"></span>
                <ProtectionToggles protection />
                <div class="compose-send">
                    {move || match protection.blocked() {
                        Some(reason) => view! { <span class="send-hint">{reason}</span> }.into_any(),
                        None => view! { <span class="markdown-hint">"Markdown"</span> }.into_any(),
                    }}
                    <button
                        type="button"
                        class="icon-button discard-button"
                        aria-label="Discard draft"
                        data-tooltip="Discard draft"
                        on:click=move |_| {
                            if discard_asks(form.saved.get_untracked(), form.has_content()) {
                                confirming.set(true);
                            } else {
                                leptos::task::spawn_local(close_window());
                            }
                        }
                    >
                        <Icon icon=icondata::LuTrash2 />
                    </button>
                    <button
                        type="submit"
                        class="primary"
                        aria-keyshortcuts="Meta+Enter Control+Enter"
                        data-tooltip=format!("Send  {}", crate::keys::label("Mod+Enter"))
                        disabled=move || busy.get() || protection.blocked().is_some()
                            || account.with(String::is_empty)
                    >
                        <Icon icon=icondata::LuSend />
                        {move || if busy.get() { "Sending…" } else { "Send" }}
                    </button>
                </div>
            </div>
        </form>
    }
}

/// Enter in a one-line field (To, Subject) must not submit the form: that would send the
/// message. Sending takes the Send button or Cmd/Ctrl+Enter; Enter still presses a focused
/// button and starts a new line in the text.
fn keep_enter_from_sending(event: leptos::ev::KeyboardEvent) {
    let in_field = event
        .target()
        .is_some_and(|target| target.has_type::<web_sys::HtmlInputElement>());
    if event.key() == "Enter" && in_field && !event.meta_key() && !event.ctrl_key() {
        event.prevent_default();
    }
}

/// Whether sending asks first because the subject is empty, as mail clients do; once the
/// user chose to send without one, it does not ask again.
pub(crate) fn asks_for_subject(subject: &str, send_without: bool) -> bool {
    subject.trim().is_empty() && !send_without
}

/// The question before mail without a subject goes.
#[derive(Clone, Copy)]
struct NoSubject {
    /// The question shows.
    asking: RwSignal<bool>,
    /// The user chose to send without a subject.
    send_without: StoredValue<bool>,
}

impl NoSubject {
    fn new() -> Self {
        Self {
            asking: RwSignal::new(false),
            send_without: StoredValue::new(false),
        }
    }

    /// True if sending stops to ask: the subject field gets the focus, and the question how
    /// to send without.
    fn stops(self, form: &Form, subject: NodeRef<html::Input>) -> bool {
        let empty = form
            .subject
            .with_untracked(|text| asks_for_subject(text, self.send_without.get_value()));
        if empty {
            self.asking.set(true);
            if let Some(input) = subject.get_untracked() {
                let _ = input.focus();
            }
        }
        empty
    }
}

/// Asks before mail without a subject goes; a typed subject answers it.
#[component]
fn NoSubjectQuestion(
    form: Form,
    no_subject: NoSubject,
    form_ref: NodeRef<html::Form>,
) -> impl IntoView {
    let shown = move || no_subject.asking.get() && form.subject.with(|text| text.trim().is_empty());
    let send_anyway = move |_| {
        no_subject.send_without.set_value(true);
        no_subject.asking.set(false);
        if let Some(element) = form_ref.get_untracked() {
            let _ = element.request_submit();
        }
    };
    view! {
        <Show when=shown>
            <div class="compose-banner warning" role="alertdialog" aria-label="No subject">
                <Icon icon=icondata::LuCircleAlert />
                <span class="compose-banner-text">"Send this message without a subject?"</span>
                <button type="button" class="ghost" on:click=send_anyway>
                    "Send without subject"
                </button>
            </div>
        </Show>
    }
}

/// Counts the user's edits for the autosave: every field, and the protection choice once the
/// user has edited something (until then, it only follows the account's defaults).
fn watch_edits(form: &Form) {
    let form = *form;
    Effect::new(move |previous: Option<()>| {
        form.track_fields();
        if previous.is_some() {
            form.edited();
        }
    });
    let protection = form.protection;
    Effect::new(move |previous: Option<()>| {
        protection.scheme.track();
        protection.sign.track();
        protection.encrypt.track();
        let touched = form.saved.get_untracked().is_some()
            || form.autosave.with_value(|autosave| autosave.edits > 0);
        if previous.is_some() && touched {
            form.edited();
        }
    });
}

/// Cmd/Ctrl+Enter sends; Escape closes (the draft is saved first) or leaves the discard
/// question. Escape that a recipient list or a dialog took is left alone.
fn handle_keys(
    form: &Form,
    form_ref: NodeRef<html::Form>,
    confirming: RwSignal<bool>,
    close_failed: RwSignal<bool>,
) {
    let form = *form;
    let keys = window_event_listener(leptos::ev::keydown, move |event| {
        if event.default_prevented() {
            return;
        }
        match event.key().as_str() {
            "Enter"
                if (event.meta_key() || event.ctrl_key()) && !crate::keys::is_composing(&event) =>
            {
                event.prevent_default();
                if let Some(element) = form_ref.get_untracked() {
                    let _ = element.request_submit();
                }
            }
            "Escape" if !dialog_open() => {
                event.prevent_default();
                if confirming.get_untracked() {
                    confirming.set(false);
                } else {
                    leptos::task::spawn_local(async move {
                        close_failed.set(!form.close().await);
                    });
                }
            }
            _ => {}
        }
    });
    on_cleanup(move || keys.remove());
}

/// Whether a modal dialog (the key review) is open: its Escape is its own.
fn dialog_open() -> bool {
    web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.query_selector("dialog[open]").ok().flatten())
        .is_some()
}

/// The title of the message and the save indicator.
#[component]
fn ComposeHeader(form: Form) -> impl IntoView {
    let title = move || {
        let subject = form.subject.get();
        if subject.trim().is_empty() {
            "New message".to_owned()
        } else {
            subject
        }
    };
    let indicator = move || match form.status.get() {
        SaveStatus::Unsaved => None,
        SaveStatus::Saving => Some(("save-state saving", "Saving…".to_owned())),
        SaveStatus::Saved => Some((
            "save-state saved",
            if form.protection.encrypt.get() || form.answers_encrypted() {
                "Saved encrypted".to_owned()
            } else {
                "Saved".to_owned()
            },
        )),
        SaveStatus::Failed(_) => Some(("save-state failed", "Not saved".to_owned())),
    };
    view! {
        <div class="compose-titlebar">
            <h1 class="ellipsis">{title}</h1>
            <span class="compose-save" role="status" aria-live="polite">
                {move || {
                    indicator()
                        .map(|(class, text)| {
                            let icon = match form.status.get_untracked() {
                                SaveStatus::Saving => icondata::LuLoaderCircle,
                                SaveStatus::Failed(_) => icondata::LuCircleAlert,
                                _ => icondata::LuCloudCheck,
                            };
                            view! {
                                <span class=class>
                                    <Icon icon />
                                    {text}
                                </span>
                            }
                        })
                }}
            </span>
        </div>
    }
}

/// Why the draft was not saved; after a failed close, the way to close anyway.
#[component]
fn SaveFailure(form: Form, close_failed: RwSignal<bool>) -> impl IntoView {
    move || {
        let SaveStatus::Failed(message) = form.status.get() else {
            return None;
        };
        Some(view! {
            <div class="compose-banner warning" role="alert">
                <Icon icon=icondata::LuCircleAlert />
                <span class="compose-banner-text">{format!("The draft was not saved: {message}")}</span>
                <Show when=move || close_failed.get()>
                    <button type="button" class="ghost danger-text" on:click=move |_| {
                        form.finished.set_value(true);
                        leptos::task::spawn_local(close_window());
                    }>
                        "Close without saving"
                    </button>
                </Show>
            </div>
        })
    }
}

/// Asks before the draft is thrown away.
#[component]
fn DiscardConfirmation(
    form: Form,
    confirming: RwSignal<bool>,
    error: RwSignal<Option<String>>,
) -> impl IntoView {
    let discard = move |_| {
        leptos::task::spawn_local(async move {
            if let Err(message) = form.discard().await {
                confirming.set(false);
                error.set(Some(message));
            }
        });
    };
    let text = if form.saved.get_untracked().is_some() {
        "Discard this draft? It is deleted here and from the Drafts mailbox."
    } else {
        "Discard this message? What you wrote is lost."
    };
    view! {
        <div class="compose-banner danger" role="alertdialog" aria-label="Discard draft">
            <Icon icon=icondata::LuTrash2 />
            <span class="compose-banner-text">{text}</span>
            <button type="button" class="ghost" autofocus=true on:click=move |_| confirming.set(false)>
                "Keep editing"
            </button>
            <button type="button" class="danger-button" on:click=discard>
                "Discard"
            </button>
        </div>
    }
}

/// What sending an answer or forward of encrypted mail unencrypted reveals: its quoted text
/// and subject, and the attachments the draft carries (a forward's are the original's).
pub(crate) fn unencrypted_answer_warning(has_attachments: bool) -> &'static str {
    if has_attachments {
        "The message you answer or forward was encrypted. Sent without encryption, its quoted \
         text, subject and attachments travel readable for anyone on the way. The draft stays \
         encrypted."
    } else {
        "The message you answer or forward was encrypted. Sent without encryption, its quoted \
         text and subject travel readable for anyone on the way. The draft stays encrypted."
    }
}

/// A reply to encrypted mail quotes its plaintext: sending it unencrypted reveals it.
#[component]
fn UnencryptedAnswerWarning(form: Form) -> impl IntoView {
    let shown = move || form.answers_encrypted() && !form.protection.encrypt.get();
    view! {
        <Show when=shown>
            <div class="compose-banner warning" role="alert">
                <Icon icon=icondata::LuLockOpen />
                <span class="compose-banner-text">
                    {move || unencrypted_answer_warning(
                        form.attachments.with(|attached| !attached.is_empty()),
                    )}
                </span>
                <button
                    type="button"
                    class="ghost"
                    on:click=move |_| form.protection.encrypt.set(true)
                >
                    "Encrypt"
                </button>
            </div>
        </Show>
    }
}

/// The accounts that can send, as their identity (`Name <address>`); `selected` is
/// preselected. Without one, the form says how to add one.
#[component]
fn SendingAccounts(selected: String, from: Option<String>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let accounts = ui.accounts.get_untracked();
    let several = accounts
        .iter()
        .filter(|account| account.sender.is_some())
        .count()
        > 1;
    let options: Vec<_> = accounts
        .iter()
        .flat_map(|account| sending_choices(account, several))
        .map(|(value, label, account, email, default)| {
            let is_selected = account == selected
                && from
                    .as_ref()
                    .map_or(default, |from| from.eq_ignore_ascii_case(&email));
            view! { <option value=value selected=is_selected>{label}</option> }
        })
        .collect();
    if options.is_empty() {
        ui.notify(
            NoticeKind::Info,
            "No account can send yet: add one with an email address and SMTP server.",
        );
    }
    options.collect_view()
}

/// The paperclip button with its hidden file input.
#[component]
fn AttachButton(
    attachments: RwSignal<Vec<DraftAttachment>>,
    error: RwSignal<Option<String>>,
) -> impl IntoView {
    let file_input = NodeRef::<html::Input>::new();
    let on_files = move |event: leptos::ev::Event| {
        let input: web_sys::HtmlInputElement = event_target(&event);
        leptos::task::spawn_local(async move {
            match read_files(&input).await {
                Ok(files) => attachments.update(|attached| attached.extend(files)),
                Err(message) => error.set(Some(message)),
            }
            // The same file can be picked again.
            input.set_value("");
        });
    };
    view! {
        <button
            type="button"
            class="icon-button"
            aria-label="Attach files"
            data-tooltip="Attach files"
            on:click=move |_| {
                if let Some(input) = file_input.get_untracked() {
                    input.click();
                }
            }
        >
            <Icon icon=icondata::LuPaperclip />
        </button>
        <input class="file-input" type="file" multiple node_ref=file_input on:change=on_files />
    }
}

/// The attached files as chips, each with a button to remove it.
#[component]
fn AttachmentList(attachments: RwSignal<Vec<DraftAttachment>>) -> impl IntoView {
    view! {
        <ul class="compose-attachments">
            {move || {
                attachments
                    .get()
                    .into_iter()
                    .enumerate()
                    .map(|(index, attachment)| {
                        let size = format::size(attachment.data.len());
                        view! {
                            <li class="attachment-chip">
                                <span class="file-icon"><Icon icon=icondata::LuPaperclip /></span>
                                <span class="file-text">
                                    <span class="file-name ellipsis">{attachment.filename}</span>
                                    <span class="file-size">{size}</span>
                                </span>
                                <button
                                    type="button"
                                    class="icon-button"
                                    aria-label="Remove attachment"
                                    on:click=move |_| attachments.update(|attached| {
                                        attached.remove(index);
                                    })
                                >
                                    <Icon icon=icondata::LuX />
                                </button>
                            </li>
                        }
                    })
                    .collect_view()
            }}
        </ul>
    }
}

/// The picked files with their contents.
async fn read_files(input: &web_sys::HtmlInputElement) -> Result<Vec<DraftAttachment>, String> {
    let Some(files) = input.files() else {
        return Ok(Vec::new());
    };
    let mut attachments = Vec::new();
    for index in 0..files.length() {
        let Some(file) = files.get(index) else {
            continue;
        };
        let buffer = JsFuture::from(file.array_buffer())
            .await
            .map_err(|failure| format!("reading {} failed: {failure:?}", file.name()))?;
        let mime_type = file.type_();
        attachments.push(DraftAttachment {
            filename: file.name(),
            mime_type: if mime_type.is_empty() {
                "application/octet-stream".to_owned()
            } else {
                mime_type
            },
            data: js_sys::Uint8Array::new(&buffer).to_vec(),
        });
    }
    Ok(attachments)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Typing saves once it pauses: only the timer of the last edit saves, and edits made
    /// while a save runs are saved by the next one.
    #[test]
    fn the_draft_saves_after_the_last_edit() {
        let mut autosave = Autosave::default();
        assert!(!autosave.is_dirty());
        assert_eq!(autosave.start(), None, "nothing to save");

        let first = autosave.edit();
        let second = autosave.edit();
        assert!(!autosave.is_quiet(first), "typing went on");
        assert!(autosave.is_quiet(second));

        assert_eq!(autosave.start(), Some(2));
        assert_eq!(autosave.start(), None, "one save at a time");
        let during = autosave.edit();
        autosave.finish(true);
        assert!(autosave.is_dirty(), "the edit during the save is not saved");
        assert!(autosave.is_quiet(during));
        assert_eq!(autosave.start(), Some(3));
        autosave.finish(true);
        assert!(!autosave.is_dirty());
    }

    #[test]
    fn a_failed_save_leaves_the_edits_unsaved() {
        let mut autosave = Autosave::default();
        autosave.edit();
        assert_eq!(autosave.start(), Some(1));
        autosave.finish(false);
        assert!(autosave.is_dirty() && !autosave.is_saving());
        assert_eq!(autosave.start(), Some(1), "tried again");
    }

    /// Discard asks before anything typed or saved is lost; an empty new message just goes.
    #[test]
    fn the_unencrypted_answer_warning_names_the_attachments_it_carries() {
        assert!(unencrypted_answer_warning(true).contains("attachments"));
        assert!(!unencrypted_answer_warning(false).contains("attachments"));
        assert!(unencrypted_answer_warning(false).contains("quoted text and subject"));
    }

    /// Mail without a subject asks once before it goes; a blank subject counts as none.
    #[test]
    fn an_empty_subject_asks_before_sending() {
        assert!(asks_for_subject("", false));
        assert!(asks_for_subject("  ", false));
        assert!(
            !asks_for_subject("", true),
            "the user chose to send without"
        );
        assert!(!asks_for_subject("Figures", false));
    }

    #[test]
    fn discard_asks_when_something_would_be_lost() {
        assert!(discard_asks(Some(4), false));
        assert!(discard_asks(None, true));
        assert!(!discard_asks(None, false));
    }

    #[test]
    fn the_sender_shows_as_name_and_address() {
        let account = AccountSummary {
            id: "work".to_owned(),
            username: "robin".to_owned(),
            host: "imap.example.org".to_owned(),
            sender: Some("robin@example.org".to_owned()),
            sender_name: Some("Robin Hale".to_owned()),
            pop3: false,
            insecure_local_test: false,
            identities: Vec::new(),
            signatures: Vec::new(),
            signature_position: hermod_protocol::SignaturePosition::default(),
        };
        assert_eq!(
            identity(&account).as_deref(),
            Some("Robin Hale <robin@example.org>")
        );
        let unnamed = AccountSummary {
            sender_name: None,
            ..account.clone()
        };
        assert_eq!(identity(&unnamed).as_deref(), Some("robin@example.org"));
        let reading_only = AccountSummary {
            sender: None,
            ..account
        };
        assert_eq!(identity(&reading_only), None);
    }

    #[test]
    fn from_values_carry_the_account_and_address() {
        assert_eq!(
            split_from(&from_value("work", "a@example.org")),
            ("work".to_owned(), Some("a@example.org".to_owned()))
        );
    }
}
