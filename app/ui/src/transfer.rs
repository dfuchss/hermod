//! Import and export: mail files into a folder and a folder into an mbox file, an `.eml` folder
//! tree into a POP3 account and a folder into one (from the folder menu), a message as an `.eml` file (from the reader), and the settings (from Settings >
//! Accounts). The backend asks for the files; while an import or export runs, a dialog shows
//! its progress with Cancel, and an import ends with what it did per message.

use crate::dialog::Modal;
use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use crate::tauri::call;
use gloo_timers::future::TimeoutFuture;
use hermod_protocol::{
    ExportReport, ImportIssueKind, ImportReport, MailboxSummary, SettingsChange, SettingsImport,
    SettingsImported, SettingsPreview, TransferProgress,
};
use leptos::prelude::*;
use serde::Serialize;
use std::cell::Cell;
use std::rc::Rc;

/// How often a running transfer's progress is asked for.
const POLL_MILLISECONDS: u32 = 250;

/// The most issues an import's summary lists.
const SHOWN_ISSUES: usize = 50;

/// What the transfer dialog shows.
#[derive(Debug, Clone, PartialEq)]
enum Shown {
    Running {
        title: String,
        transfer: u64,
        progress: TransferProgress,
        /// The progress counts bytes (an import), else messages.
        bytes: bool,
    },
    Imported {
        folder: String,
        report: ImportReport,
        /// An `.eml` folder tree: duplicates are mail the account has anywhere.
        tree: bool,
    },
    Settings(SettingsPreview),
}

/// The transfer dialog's state; provided once by the app.
#[derive(Clone, Copy)]
pub(crate) struct Transfers {
    shown: RwSignal<Option<Shown>>,
}

impl Transfers {
    pub(crate) fn provide() -> Self {
        let transfers = Self {
            shown: RwSignal::new(None),
        };
        provide_context(transfers);
        transfers
    }

    fn close(self) {
        self.shown.set(None);
    }
}

#[derive(Serialize)]
pub(crate) struct TransferArgument {
    pub(crate) transfer: u64,
}

#[derive(Serialize)]
struct ImportArguments {
    mailbox: i64,
    transfer: u64,
}

#[derive(Serialize)]
struct ExportArguments<'a> {
    mailbox: i64,
    name: &'a str,
    transfer: u64,
}

#[derive(Serialize)]
struct SaveArguments<'a> {
    id: i64,
    subject: &'a str,
}

#[derive(Serialize)]
struct ChoiceArgument<'a> {
    choice: &'a SettingsImport,
}

/// A new id for a transfer, to ask for its progress.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a random number from 0 to 2^53, whole by the cast"
)]
pub(crate) fn new_transfer() -> u64 {
    // Below 2^53, so the number survives JavaScript.
    (js_sys::Math::random() * 9_007_199_254_740_991.0) as u64
}

/// Shows the progress of `transfer` (once the backend runs it) until `done` is set.
async fn follow(
    transfers: Transfers,
    transfer: u64,
    title: String,
    bytes: bool,
    done: Rc<Cell<bool>>,
) {
    while !done.get() {
        TimeoutFuture::new(POLL_MILLISECONDS).await;
        if done.get() {
            break;
        }
        if let Ok(Some(progress)) =
            call::<Option<TransferProgress>>("transfer_progress", TransferArgument { transfer })
                .await
            && !done.get()
        {
            transfers.shown.set(Some(Shown::Running {
                title: title.clone(),
                transfer,
                progress,
                bytes,
            }));
        }
    }
}

/// Asks for mail files and imports them into `mailbox`.
pub(crate) fn import_into(ui: Ui, transfers: Transfers, mailbox: &MailboxSummary) {
    let (id, account, folder) = (
        mailbox.id,
        mailbox.account.clone(),
        mailbox.display_name.clone(),
    );
    let transfer = new_transfer();
    let done = Rc::new(Cell::new(false));
    let title = format!("Importing into {folder}");
    leptos::task::spawn_local(follow(transfers, transfer, title, true, Rc::clone(&done)));
    leptos::task::spawn_local(async move {
        let arguments = ImportArguments {
            mailbox: id,
            transfer,
        };
        let result = call::<Option<ImportReport>>("import_mail", arguments).await;
        done.set(true);
        transfers.close();
        match result {
            Ok(Some(report)) => {
                ui.changed_locally(account);
                transfers.shown.set(Some(Shown::Imported {
                    folder,
                    report,
                    tree: false,
                }));
            }
            Ok(None) => {}
            Err(error) => ui.error(&error),
        }
    });
}

#[derive(Serialize)]
struct TreeImportArguments<'a> {
    account: &'a str,
    parent: Option<i64>,
    transfer: u64,
}

/// Asks for an `.eml` folder tree and imports it into the POP3 account `account`, inside
/// `parent` (None: at the top).
pub(crate) fn import_tree(
    ui: Ui,
    transfers: Transfers,
    account: String,
    parent: Option<&MailboxSummary>,
) {
    let place = parent.map_or_else(|| account.clone(), |mailbox| mailbox.display_name.clone());
    let parent = parent.map(|mailbox| mailbox.id);
    let transfer = new_transfer();
    let done = Rc::new(Cell::new(false));
    let title = format!("Importing a folder tree into {place}");
    leptos::task::spawn_local(follow(transfers, transfer, title, true, Rc::clone(&done)));
    leptos::task::spawn_local(async move {
        let arguments = TreeImportArguments {
            account: &account,
            parent,
            transfer,
        };
        let result = call::<Option<ImportReport>>("import_eml_tree", arguments).await;
        done.set(true);
        transfers.close();
        // Batches stored before an error stay: show them either way.
        ui.changed_locally(account);
        match result {
            Ok(Some(report)) => {
                transfers.shown.set(Some(Shown::Imported {
                    folder: place,
                    report,
                    tree: true,
                }));
            }
            Ok(None) => {}
            Err(error) => ui.error(&error),
        }
    });
}

/// Asks for a directory and writes `mailbox` with its folders there as an `.eml` folder tree.
pub(crate) fn export_tree(ui: Ui, transfers: Transfers, mailbox: &MailboxSummary) {
    let (id, folder) = (mailbox.id, mailbox.display_name.clone());
    let transfer = new_transfer();
    let done = Rc::new(Cell::new(false));
    let title = format!("Exporting {folder} as a folder tree");
    leptos::task::spawn_local(follow(transfers, transfer, title, false, Rc::clone(&done)));
    leptos::task::spawn_local(async move {
        let arguments = ImportArguments {
            mailbox: id,
            transfer,
        };
        let result = call::<Option<ExportReport>>("export_eml_tree", arguments).await;
        done.set(true);
        transfers.close();
        report_export(ui, &folder, result);
    });
}

/// Asks where to save `mailbox` as an mbox file and writes it.
pub(crate) fn export_folder(ui: Ui, transfers: Transfers, mailbox: &MailboxSummary) {
    let (id, folder) = (mailbox.id, mailbox.display_name.clone());
    let transfer = new_transfer();
    let done = Rc::new(Cell::new(false));
    let title = format!("Exporting {folder}");
    leptos::task::spawn_local(follow(transfers, transfer, title, false, Rc::clone(&done)));
    leptos::task::spawn_local(async move {
        let arguments = ExportArguments {
            mailbox: id,
            name: &folder,
            transfer,
        };
        let result = call::<Option<ExportReport>>("export_folder", arguments).await;
        done.set(true);
        transfers.close();
        report_export(ui, &folder, result);
    });
}

/// Tells how an export went.
fn report_export(ui: Ui, folder: &str, result: Result<Option<ExportReport>, String>) {
    match result {
        Ok(Some(report)) if report.cancelled => {
            ui.notify(NoticeKind::Info, "Export cancelled.");
        }
        Ok(Some(report)) if report.skipped > 0 => ui.notify(
            NoticeKind::Info,
            format!(
                "Exported {} from {folder}; {} stored by the header only, skipped: {}.",
                messages(report.messages),
                messages(report.skipped),
                report.skipped_subjects.join(", "),
            ),
        ),
        Ok(Some(report)) => ui.notify(
            NoticeKind::Success,
            format!("Exported {} from {folder}.", messages(report.messages)),
        ),
        Ok(None) => {}
        Err(error) => ui.error(&error),
    }
}

/// Asks where to save the message and writes it as an `.eml` file.
pub(crate) fn save_message(ui: Ui, id: i64, subject: String) {
    leptos::task::spawn_local(async move {
        let saved = call::<bool>(
            "save_message_eml",
            SaveArguments {
                id,
                subject: &subject,
            },
        )
        .await;
        if ui.report(saved) == Some(true) {
            ui.notify(NoticeKind::Success, "Saved the message.");
        }
    });
}

/// Asks where to save the settings and writes them.
pub(crate) fn export_settings(ui: Ui) {
    leptos::task::spawn_local(async move {
        if ui.report(call::<bool>("export_settings", ()).await) == Some(true) {
            ui.notify(
                NoticeKind::Success,
                "Saved the settings, without passwords.",
            );
        }
    });
}

/// Asks for a settings file and shows what importing it would do.
pub(crate) fn import_settings(ui: Ui, transfers: Transfers) {
    leptos::task::spawn_local(async move {
        let preview = call::<Option<SettingsPreview>>("preview_settings_import", ()).await;
        if let Some(Some(preview)) = ui.report(preview) {
            transfers.shown.set(Some(Shown::Settings(preview)));
        }
    });
}

fn messages(count: u32) -> String {
    if count == 1 {
        "1 message".to_owned()
    } else {
        format!("{count} messages")
    }
}

/// The transfer dialog; placed once in the app.
#[component]
pub(crate) fn TransferDialog() -> impl IntoView {
    let transfers = expect_context::<Transfers>();
    let open = Signal::derive(move || transfers.shown.with(Option::is_some));
    // A running transfer is not closed by Escape: Cancel stops it.
    let on_close = move || {
        if !transfers
            .shown
            .with_untracked(|shown| matches!(shown, Some(Shown::Running { .. })))
        {
            transfers.close();
        }
    };
    view! {
        <Modal open on_close class="transfer-dialog">
            {move || match transfers.shown.get() {
                Some(Shown::Running { title, transfer, progress, bytes }) => {
                    view! { <Running title transfer progress bytes /> }.into_any()
                }
                Some(Shown::Imported { folder, report, tree }) => view! { <Imported folder report tree /> }.into_any(),
                Some(Shown::Settings(preview)) => view! { <SettingsChoice preview /> }.into_any(),
                None => ().into_any(),
            }}
        </Modal>
    }
}

#[component]
fn Running(title: String, transfer: u64, progress: TransferProgress, bytes: bool) -> impl IntoView {
    let cancelling = RwSignal::new(false);
    let cancel = move |_| {
        cancelling.set(true);
        leptos::task::spawn_local(async move {
            let _ = call::<()>("cancel_transfer", TransferArgument { transfer }).await;
        });
    };
    let detail = if bytes {
        format!(
            "{} read, {} of {}",
            messages(progress.messages),
            bytesize::ByteSize::b(progress.done).display().si(),
            bytesize::ByteSize::b(progress.total).display().si()
        )
    } else {
        format!(
            "{} of {}",
            progress.done,
            messages(u32::try_from(progress.total).unwrap_or(u32::MAX))
        )
    };
    view! {
        <div class="dialog-body" aria-busy="true">
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuArrowDownUp /></div>
                <div>
                    <h3>{title}</h3>
                    <p class="hint" aria-live="polite">{detail}</p>
                </div>
            </div>
            <progress class="transfer-progress" max=progress.total.max(1).to_string() value=progress.done.to_string()></progress>
            <div class="dialog-actions">
                <button type="button" autofocus disabled=move || cancelling.get() on:click=cancel>
                    {move || if cancelling.get() { "Cancelling…" } else { "Cancel" }}
                </button>
            </div>
        </div>
    }
}

#[component]
fn Imported(folder: String, report: ImportReport, tree: bool) -> impl IntoView {
    let transfers = expect_context::<Transfers>();
    let mut lines = vec![format!(
        "{} imported into {folder}.",
        messages(report.imported)
    )];
    if report.folders > 0 {
        lines.push(if report.folders == 1 {
            "1 folder created.".to_owned()
        } else {
            format!("{} folders created.", report.folders)
        });
    }
    if report.uploading {
        lines.push("They go up to the server in the background.".to_owned());
    }
    let duplicates = if tree {
        "left out: the account has them already"
    } else {
        "left out: the folder has them already"
    };
    let skipped = if tree {
        "skipped: not .eml files"
    } else {
        "skipped: marked deleted in the file"
    };
    for (count, what) in [
        (report.duplicates, duplicates),
        (report.skipped, skipped),
        (report.failed, "could not be imported"),
    ] {
        if count > 0 {
            lines.push(format!("{} {what}.", messages(count)));
        }
    }
    if report.cancelled {
        lines.push("You cancelled the import; what was imported until then stays.".to_owned());
    }
    if let Some(error) = &report.error {
        lines.push(format!(
            "The import stopped early ({error}); what was imported until then stays."
        ));
    }
    let issues = report
        .issues
        .into_iter()
        .take(SHOWN_ISSUES)
        .map(|issue| {
            let kind = match issue.kind {
                ImportIssueKind::Duplicate => "Duplicate",
                ImportIssueKind::Skipped => "Skipped",
                ImportIssueKind::Failed => "Failed",
            };
            let place = if issue.message == 0 {
                issue.file.clone()
            } else {
                format!("{}, message {}", issue.file, issue.message)
            };
            let subject = issue
                .subject
                .map_or_else(String::new, |subject| format!(" \u{201c}{subject}\u{201d}"));
            view! { <li><strong>{kind}</strong>" " {place}{subject}": " {issue.reason}</li> }
        })
        .collect_view();
    view! {
        <div class="dialog-body">
            <div class="dialog-header">
                <div class="dialog-icon"><Icon icon=icondata::LuFolderInput /></div>
                <div>
                    <h3>"Import finished"</h3>
                    {lines.into_iter().map(|line| view! { <p>{line}</p> }).collect_view()}
                </div>
            </div>
            <ul class="transfer-issues" aria-label="Messages not imported">{issues}</ul>
            <div class="dialog-actions">
                <button type="button" class="primary" autofocus on:click=move |_| transfers.close()>"Close"</button>
            </div>
        </div>
    }
}

/// Whether an account of the preview can be chosen, and starts chosen.
fn choosable(change: SettingsChange) -> bool {
    matches!(change, SettingsChange::Create | SettingsChange::Update)
}

fn change_label(change: SettingsChange) -> &'static str {
    match change {
        SettingsChange::Create => "New",
        SettingsChange::Update => "Changes",
        SettingsChange::Unchanged => "Unchanged",
        SettingsChange::Refused => "Not imported",
    }
}

#[component]
fn SettingsChoice(preview: SettingsPreview) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let transfers = expect_context::<Transfers>();
    let chosen = RwSignal::new(
        preview
            .accounts
            .iter()
            // An account with servers outside its domain only once the user trusts them.
            .filter(|account| choosable(account.change) && account.foreign_hosts.is_empty())
            .map(|account| account.id.clone())
            .collect::<Vec<_>>(),
    );
    let signatures = RwSignal::new(true);
    let preferences = RwSignal::new(false);
    let token = preview.token;
    let rows = preview
        .accounts
        .into_iter()
        .map(|account| view! { <AccountChoice account chosen /> })
        .collect_view();
    let new_signatures = preview.new_signatures.join(", ");
    let submit = move |event: leptos::ev::SubmitEvent| {
        event.prevent_default();
        let choice = SettingsImport {
            token,
            accounts: chosen.get_untracked(),
            signatures: signatures.get_untracked(),
            preferences: preferences.get_untracked(),
        };
        transfers.close();
        leptos::task::spawn_local(apply_settings(ui, choice));
    };
    view! {
        <form class="dialog-body form" on:submit=submit>
            <crate::settings::DialogHeading icon=icondata::LuFileInput title="Import settings"
                text="Choose what to take over. Passwords are not in the file: Hermod asks for the password of each new account." />
            <div class="settings-group transfer-accounts">{rows}</div>
            <label class="checkbox-row">
                <input type="checkbox" prop:checked=move || signatures.get() on:change=move |event| signatures.set(event_target_checked(&event)) />
                "Signatures and the imported accounts' identities"
                {(!new_signatures.is_empty()).then(|| view! { <span class="hint">{format!(" (new: {new_signatures})")}</span> })}
            </label>
            <label class="checkbox-row">
                <input type="checkbox" prop:checked=move || preferences.get() on:change=move |event| preferences.set(event_target_checked(&event)) />
                "Preferences (appearance, reading, compose, undo, notifications)"
            </label>
            <div class="dialog-actions">
                <button type="button" on:click=move |_| transfers.close()>"Cancel"</button>
                <button type="submit" class="primary">"Import"</button>
            </div>
        </form>
    }
}

#[component]
fn AccountChoice(
    account: hermod_protocol::AccountChange,
    chosen: RwSignal<Vec<String>>,
) -> impl IntoView {
    let id = StoredValue::new(account.id.clone());
    let enabled = choosable(account.change);
    let detail = match &account.reason {
        Some(reason) => format!("{} · {} · {reason}", account.kind, account.server),
        None => format!("{} · {}", account.kind, account.server),
    };
    let foreign = (!account.foreign_hosts.is_empty()).then(|| {
        let hosts = account.foreign_hosts.join(", ");
        view! {
            <span class="hint foreign-hosts">
                {format!("Servers outside the address's domain: {hosts}. Choose it only if you trust them with the password.")}
            </span>
        }
    });
    let toggle = move |event: leptos::ev::Event| {
        let on = event_target_checked(&event);
        let id = id.get_value();
        chosen.update(|chosen| {
            chosen.retain(|known| *known != id);
            if on {
                chosen.push(id);
            }
        });
    };
    view! {
        <label class="setting-row account-row">
            <input type="checkbox" disabled=!enabled
                prop:checked=move || id.with_value(|id| chosen.with(|chosen| chosen.contains(id)))
                on:change=toggle />
            <div class="setting-text">
                <span class="setting-label">{account.id.clone()}" " <span class="badge">{change_label(account.change)}</span></span>
                <span class="hint ellipsis">{detail}</span>
                {foreign}
            </div>
        </label>
    }
}

/// Imports the chosen settings, then asks for the new accounts' passwords.
async fn apply_settings(ui: Ui, choice: SettingsImport) {
    let imported =
        call::<SettingsImported>("apply_settings_import", ChoiceArgument { choice: &choice }).await;
    let Some(imported) = ui.report(imported) else {
        return;
    };
    ui.load_accounts().await;
    for (account, reason) in &imported.failed {
        ui.error(&format!("{account} was not imported: {reason}"));
    }
    let changed = imported.created.len() + imported.updated.len();
    if changed > 0 || imported.failed.is_empty() {
        let accounts = if changed == 1 {
            "1 account".to_owned()
        } else {
            format!("{changed} accounts")
        };
        ui.notify(
            NoticeKind::Success,
            format!("Imported the settings ({accounts})."),
        );
    }
    for account in imported.created {
        ui.request_password(account);
    }
}
