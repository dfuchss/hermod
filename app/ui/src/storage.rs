//! The Storage section of the settings: what each IMAP account downloads (for the account and
//! per folder), what the mail takes on this computer, and Free space, which drops the bodies
//! of old or large mail the server keeps (after showing what it would free); and the folder
//! of the mail data (`data_location`).

use crate::api;
use crate::dialog::Modal;
use crate::icon::Icon;
use crate::settings::{AccountPicker, SettingRow};
use crate::state::{NoticeKind, Ui};
use crate::toasts::NewToast;
use hermod_protocol::{
    AccountStorage, BodyDownload, DatabaseCompaction, DownloadOptions, DownloadPolicy,
    FolderDownload, FreeSpace, FreeSpaceRequest, MailboxSummary,
};
use leptos::prelude::*;

/// The ages offered for whole messages and for Free space, in days.
const AGES: [u32; 4] = [30, 90, 180, 365];
/// The sizes offered, in KB.
const SIZES: [u32; 4] = [100, 1024, 5120, 25_600];

/// "12.3 MB": a byte count as people read it.
pub(crate) fn size_text(bytes: u64) -> String {
    const KB: u64 = 1024;
    if bytes < KB {
        return format!("{bytes} bytes");
    }
    let (value, unit) = if bytes < KB * KB {
        (bytes * 10 / KB, "KB")
    } else if bytes < KB * KB * KB {
        (bytes * 10 / (KB * KB), "MB")
    } else {
        (bytes * 10 / (KB * KB * KB), "GB")
    };
    if value >= 100 || value % 10 == 0 {
        format!("{} {unit}", value / 10)
    } else {
        format!("{}.{} {unit}", value / 10, value % 10)
    }
}

fn messages_text(count: u64) -> String {
    if count == 1 {
        "1 message".to_owned()
    } else {
        format!("{count} messages")
    }
}

fn age_text(days: u32) -> String {
    match days {
        365 => "a year".to_owned(),
        730 => "two years".to_owned(),
        days => format!("{days} days"),
    }
}

fn kb_text(kb: u32) -> String {
    size_text(u64::from(kb) * 1024)
}

/// The offered `choices` with `current` among them (a value set in the accounts file).
fn choices(offered: &[u32], current: Option<u32>) -> Vec<u32> {
    let mut all = offered.to_vec();
    if let Some(current) = current.filter(|current| !all.contains(current)) {
        all.push(current);
        all.sort_unstable();
    }
    all
}

/// A select of "no limit" and `offered` (labelled by `label`); `on_pick` gets the choice.
fn limit_select(
    offered: &'static [u32],
    none: &'static str,
    label: fn(u32) -> String,
    current: impl Fn() -> Option<u32> + Copy + Send + Sync + 'static,
    on_pick: impl Fn(Option<u32>) + Copy + Send + Sync + 'static,
) -> impl IntoView {
    view! {
        <select on:change=move |event| on_pick(event_target_value(&event).parse().ok())>
            <option value="" selected=move || current().is_none()>{none}</option>
            {move || choices(offered, current()).into_iter().map(|value| view! {
                <option value=value.to_string() selected=move || current() == Some(value)>{label(value)}</option>
            }).collect_view()}
        </select>
    }
}

/// The folder settings of `name` in `options`.
fn folder_of<'a>(options: &'a DownloadOptions, name: &str) -> Option<&'a FolderDownload> {
    options.folders.iter().find(|folder| folder.name == name)
}

/// Changes the settings of folder `name`, dropping it from the list once it is plain again.
pub(crate) fn change_folder(
    options: &mut DownloadOptions,
    name: &str,
    change: impl FnOnce(&mut FolderDownload),
) {
    let mut folder = folder_of(options, name).cloned().unwrap_or(FolderDownload {
        name: name.to_owned(),
        sync: true,
        policy: None,
    });
    change(&mut folder);
    options.folders.retain(|kept| kept.name != name);
    if !folder.sync || folder.policy.is_some() {
        options.folders.push(folder);
    }
}

/// The download options of the chosen account, and saving them.
#[derive(Clone, Copy)]
struct Downloads {
    ui: Ui,
    account: RwSignal<String>,
    options: RwSignal<Option<DownloadOptions>>,
}

impl Downloads {
    fn load(self, id: String) {
        leptos::task::spawn_local(async move {
            let loaded = api::download_options(&id).await;
            if self.account.try_get_untracked().as_deref() == Some(id.as_str()) {
                let _ = self.options.try_set(self.ui.report(loaded));
            }
        });
    }

    /// Changes the options and saves them; if the backend refuses, the saved ones show again.
    fn save(self, change: impl FnOnce(&mut DownloadOptions)) {
        let Some(mut changed) = self.options.get_untracked() else {
            return;
        };
        change(&mut changed);
        self.options.set(Some(changed.clone()));
        leptos::task::spawn_local(async move {
            match api::set_download_options(&changed).await {
                // The sidebar greys the folders left out.
                Ok(saved) => self.ui.load_mailboxes(&saved.account, false).await,
                Err(error) => {
                    self.ui.error(&error);
                    self.load(changed.account);
                }
            }
        });
    }

    fn policy(self) -> DownloadPolicy {
        self.options
            .with(|options| options.as_ref().map(|options| options.policy))
            .unwrap_or_default()
    }
}

#[component]
pub(crate) fn StorageSection() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let account = RwSignal::new(String::new());
    let downloads = Downloads {
        ui,
        account,
        options: RwSignal::new(None),
    };
    let pop3 = move || {
        let id = account.get();
        ui.accounts
            .with(|accounts| accounts.iter().any(|known| known.id == id && known.pop3))
    };
    Effect::new(move |_| {
        let id = account.get();
        downloads.options.set(None);
        if !id.is_empty() && !pop3() {
            downloads.load(id);
        }
    });
    view! {
        <h2>"Storage"</h2>
        // For every account: where the data lives and the database; then what each account
        // downloads and takes.
        <crate::data_location::DataLocationSection />
        <DatabaseSection />
        <h3 class="settings-subheading">"Per account"</h3>
        <p class="hint">"What Hermod downloads from the IMAP servers and keeps on this computer. Changes apply from the next sync."</p>
        <AccountPicker chosen=account sending_only=false />
        <Show when=pop3>
            <p class="hint">"POP3 mail lives only on this computer: Hermod keeps all of it whole."</p>
        </Show>
        <Show when=move || downloads.options.with(Option::is_some)>
            <DownloadControls downloads />
            <FolderList downloads />
        </Show>
        <StorageUse account />
    }
}

/// Whole messages or headers only, and the age and size limits of whole messages.
#[component]
fn DownloadControls(downloads: Downloads) -> impl IntoView {
    let headers = move || downloads.policy().bodies == BodyDownload::Headers;
    let bodies = move |bodies: BodyDownload, label: &'static str| {
        view! {
            <button type="button" aria-pressed=move || (downloads.policy().bodies == bodies).to_string()
                on:click=move |_| downloads.save(|options| options.policy.bodies = bodies)>{label}</button>
        }
    };
    let age = move || downloads.policy().max_age_days;
    let size = move || downloads.policy().max_size_kb;
    view! {
        <div class="settings-group">
            <SettingRow label="Download" hint="Headers only: a message's body comes when you open it. The local search finds such mail by subject and sender; Search on server finds the rest.">
                <div class="segmented">
                    {bodies(BodyDownload::Full, "Whole messages")}
                    {bodies(BodyDownload::Headers, "Headers only")}
                </div>
            </SettingRow>
            <Show when=move || !headers()>
                <SettingRow label="Whole if younger than" hint="Older mail is kept by its header until you open it.">
                    {limit_select(&AGES, "Any age", age_text, age, move |days| downloads.save(|options| options.policy.max_age_days = days))}
                </SettingRow>
                <SettingRow label="Whole if smaller than" hint="Larger mail is kept by its header until you open it.">
                    {limit_select(&SIZES, "Any size", kb_text, size, move |kb| downloads.save(|options| options.policy.max_size_kb = kb))}
                </SettingRow>
            </Show>
        </div>
    }
}

/// Each folder of the account: synced or not, and what it downloads.
#[component]
fn FolderList(downloads: Downloads) -> impl IntoView {
    let ui = downloads.ui;
    let folders = move || {
        let id = downloads.account.get();
        ui.mailboxes
            .with(|mailboxes| mailboxes.get(&id).cloned().unwrap_or_default())
    };
    view! {
        <h3 class="settings-subheading">"Folders"</h3>
        <p class="hint settings-subhint">"A folder that is not synced is still listed; opening it fetches it once. The Inbox is always synced, Drafts always whole."</p>
        <div class="settings-group folder-downloads">
            {move || {
                let mut all = folders();
                // The Inbox first, as in the sidebar.
                all.sort_by_key(|mailbox| !mailbox.name.eq_ignore_ascii_case("INBOX"));
                all.iter().map(|mailbox| {
                    let drafts = crate::drafts::is_drafts(mailbox, &all);
                    view! { <FolderRow downloads mailbox=mailbox.clone() drafts /> }
                }).collect_view()
            }}
        </div>
    }
}

#[component]
fn FolderRow(downloads: Downloads, mailbox: MailboxSummary, drafts: bool) -> impl IntoView {
    let name = StoredValue::new(mailbox.name.clone());
    let inbox = mailbox.name.eq_ignore_ascii_case("INBOX");
    let folder = move || {
        downloads.options.with(|options| {
            options
                .as_ref()
                .and_then(|options| name.with_value(|name| folder_of(options, name).cloned()))
        })
    };
    let synced = move || folder().is_none_or(|folder| folder.sync);
    let choice = move || match folder().and_then(|folder| folder.policy) {
        None => "",
        Some(policy) if policy.is_full() => "full",
        Some(_) => "headers",
    };
    let pick = move |value: String| {
        let policy = match value.as_str() {
            "full" => Some(DownloadPolicy::default()),
            "headers" => Some(DownloadPolicy {
                bodies: BodyDownload::Headers,
                ..DownloadPolicy::default()
            }),
            _ => None,
        };
        downloads.save(|options| {
            name.with_value(|name| change_folder(options, name, |folder| folder.policy = policy));
        });
    };
    let toggle = move |on: bool| {
        downloads.save(|options| {
            name.with_value(|name| change_folder(options, name, |folder| folder.sync = on));
        });
    };
    let label = if inbox {
        "Inbox".to_owned()
    } else {
        mailbox.display_name.clone()
    };
    view! {
        <div class="setting-row" class:unsynced=move || !synced()>
            <div class="setting-text">
                <span class="setting-label">{label.clone()}</span>
                <Show when=move || !synced()>
                    <span class="hint">"Not synced: fetched when opened"</span>
                </Show>
            </div>
            <div class="setting-control">
                <select aria-label=format!("What {label} downloads") disabled=drafts
                    on:change=move |event| pick(event_target_value(&event))>
                    <option value="" selected=move || choice().is_empty()>"As the account"</option>
                    <option value="full" selected=move || choice() == "full">"Whole messages"</option>
                    <option value="headers" selected=move || choice() == "headers">"Headers only"</option>
                </select>
                <input type="checkbox" class="switch" aria-label=format!("Sync {label}") disabled=inbox
                    prop:checked=synced on:change=move |event| toggle(event_target_checked(&event)) />
            </div>
        </div>
    }
}

/// The space each account's mail takes, and Free space for the chosen account.
#[component]
fn StorageUse(account: RwSignal<String>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let usage = RwSignal::new(Vec::<AccountStorage>::new());
    let load = move || {
        leptos::task::spawn_local(async move {
            if let Some(loaded) = ui.report(api::storage_usage().await) {
                let _ = usage.try_set(loaded);
            }
        });
    };
    load();
    let row = |storage: AccountStorage| {
        view! {
            <tr>
                <th scope="row">{storage.account.clone()}</th>
                <td class="tabular">{size_text(storage.database_bytes)}</td>
                <td class="tabular">{size_text(storage.blob_bytes)}</td>
                <td class="tabular">{storage.full_messages}</td>
                <td class="tabular">{if storage.local { "–".to_owned() } else { storage.headers_only.to_string() }}</td>
            </tr>
        }
    };
    let imap = move || {
        let id = account.get();
        usage.with(|usage| {
            usage
                .iter()
                .any(|storage| storage.account == id && !storage.local)
        })
    };
    view! {
        <h3 class="settings-subheading">"Space on this computer"</h3>
        <div class="settings-group storage-usage">
        <table class="storage-table">
            <thead>
                <tr><th scope="col">"Account"</th><th scope="col">"Index"</th><th scope="col">"Messages"</th><th scope="col">"Whole"</th><th scope="col">"Headers only"</th></tr>
            </thead>
            <tbody>{move || usage.get().into_iter().map(row).collect_view()}</tbody>
        </table>
        </div>
        <Show when=imap>
            <FreeSpaceForm account reload=load />
        </Show>
    }
}

/// "Compacted: 200 MB -> 40 MB": what compacting the database did.
fn compacted_text(done: DatabaseCompaction) -> String {
    format!(
        "Compacted: {} \u{2192} {}",
        size_text(done.before_bytes),
        size_text(done.after_bytes)
    )
}

/// The size of the database and Compact database, which frees what deleted mail leaves in it.
#[component]
fn DatabaseSection() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let size = RwSignal::new(None::<u64>);
    let busy = RwSignal::new(false);
    let result = RwSignal::new(String::new());
    let load = move || {
        leptos::task::spawn_local(async move {
            let _ = size.try_set(ui.report(api::database_size().await));
        });
    };
    load();
    let compact = move |_| {
        busy.set(true);
        result.set(String::new());
        leptos::task::spawn_local(async move {
            match api::compact_database().await {
                Ok(done) => {
                    let _ = result.try_set(compacted_text(done));
                    let freed = done.before_bytes.saturating_sub(done.after_bytes);
                    ui.toast(NewToast::new(
                        NoticeKind::Success,
                        format!("Freed {}", size_text(freed)),
                    ));
                }
                Err(error) => {
                    let _ = result.try_set(error.clone());
                    ui.error(&error);
                }
            }
            load();
            let _ = busy.try_set(false);
        });
    };
    let current = move || {
        size.get()
            .map_or_default(|bytes| format!("Index: {}", size_text(bytes)))
    };
    view! {
        <h3 class="settings-subheading">"Database"</h3>
        <div class="settings-group">
            <SettingRow label="Compact database" hint="Frees space left by deleted mail; can take a minute on large stores.">
                <span class="hint tabular">{current}</span>
                <button type="button" disabled=move || busy.get() on:click=compact>
                    {move || if busy.get() { "Compacting\u{2026}" } else { "Compact database" }}
                </button>
            </SettingRow>
        </div>
        <p class="hint settings-subhint" role="status">{move || result.get()}</p>
    }
}

/// Free space for the chosen account: the criteria, what they would free, and doing it.
#[component]
fn FreeSpaceForm(
    account: RwSignal<String>,
    reload: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let older = RwSignal::new(Some(365_u32));
    let larger = RwSignal::new(None::<u32>);
    let preview = RwSignal::new(None::<FreeSpace>);
    let busy = RwSignal::new(false);
    let request = move || FreeSpaceRequest {
        account: account.get_untracked(),
        older_than_days: older.get_untracked(),
        larger_than_kb: larger.get_untracked(),
    };
    Effect::new(move |_| {
        account.track();
        older.track();
        larger.track();
        preview.set(None);
    });
    let check = move |_| {
        busy.set(true);
        let request = request();
        leptos::task::spawn_local(async move {
            let found = ui.report(api::free_space_preview(&request).await);
            let _ = preview.try_set(found);
            let _ = busy.try_set(false);
        });
    };
    let free = move || {
        busy.set(true);
        let request = request();
        leptos::task::spawn_local(async move {
            if let Some(freed) = ui.report(api::free_space(&request).await) {
                let text = format!(
                    "Freed {} from {}",
                    size_text(freed.bytes),
                    messages_text(freed.messages)
                );
                ui.toast(NewToast::new(NoticeKind::Success, text));
                reload();
            }
            let _ = preview.try_set(None);
            let _ = busy.try_set(false);
        });
    };
    let nothing = move || older.get().is_none() && larger.get().is_none();
    let empty = move || {
        preview.with(|found| {
            found
                .as_ref()
                .filter(|found| found.messages == 0)
                .map(|_| "Nothing to free with these limits")
        })
    };
    view! {
        <h3 class="settings-subheading">"Free space"</h3>
        <p class="hint settings-subhint">"Drops the stored bodies of mail the server keeps; the messages stay listed and their bodies come back when opened. Drafts, unsent mail, mail with changes waiting for the server and local folders keep theirs."</p>
        <div class="settings-group">
            <SettingRow label="Older than" hint="Mail that arrived before then.">
                {limit_select(&[30, 90, 180, 365, 730], "Any age", age_text, move || older.get(), move |days| older.set(days))}
            </SettingRow>
            <SettingRow label="Or larger than" hint="Mail of this size or more, whatever its age.">
                {limit_select(&SIZES, "Any size", kb_text, move || larger.get(), move |kb| larger.set(kb))}
            </SettingRow>
        </div>
        <div class="settings-actions free-space-actions">
            <span class="hint" role="status">{empty}</span>
            <button type="button" class="primary" disabled=move || busy.get() || nothing() on:click=check>"Show what it frees"</button>
        </div>
        <FreeSpaceDialog account preview busy on_free=free />
    }
}

/// What Free space would drop, before it does; closing it (preview None) keeps everything.
#[component]
fn FreeSpaceDialog(
    account: RwSignal<String>,
    preview: RwSignal<Option<FreeSpace>>,
    busy: RwSignal<bool>,
    on_free: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let open = Signal::derive(move || {
        preview.with(|found| found.as_ref().is_some_and(|found| found.messages > 0))
    });
    let close = move || preview.set(None);
    let summary = move || {
        preview.with(|found| {
            found.as_ref().map(|found| {
                format!(
                    "Frees about {} from {}",
                    size_text(found.bytes),
                    messages_text(found.messages)
                )
            })
        })
    };
    view! {
        <Modal open on_close=close class="free-space-dialog">
            <div class="dialog-body">
                <div class="dialog-header">
                    <div class="dialog-icon"><Icon icon=icondata::LuHardDrive /></div>
                    <div>
                        <h3>{move || format!("Free space for {}?", account.get())}</h3>
                        <p class="tabular">{summary}</p>
                    </div>
                </div>
                <p class="dialog-text">"Their bodies are dropped from this computer. The messages stay listed, the server keeps them whole, and a body comes back when you open its message."</p>
                <div class="dialog-actions">
                    <button type="button" on:click=move |_| close()>"Cancel"</button>
                    <button type="button" class="primary" autofocus disabled=move || busy.get() on:click=move |_| on_free()>"Free space"</button>
                </div>
            </div>
        </Modal>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_as_people_say_them() {
        assert_eq!(size_text(512), "512 bytes");
        assert_eq!(size_text(1536), "1.5 KB");
        assert_eq!(size_text(250 * 1024), "250 KB");
        assert_eq!(size_text(1024 * 1024), "1 MB");
        assert_eq!(size_text(12 * 1024 * 1024 + 300_000), "12 MB");
        assert_eq!(size_text(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
    }

    #[test]
    fn a_plain_folder_leaves_the_list() {
        let mut options = DownloadOptions::default();
        change_folder(&mut options, "Archive", |folder| folder.sync = false);
        assert_eq!(options.folders.len(), 1);
        assert!(!options.folders[0].sync);
        change_folder(&mut options, "Archive", |folder| folder.sync = true);
        assert_eq!(
            options.folders,
            Vec::new(),
            "synced as the account: no entry"
        );
    }

    #[test]
    fn a_value_from_the_file_is_offered() {
        assert_eq!(choices(&[30, 90], Some(45)), [30, 45, 90]);
        assert_eq!(choices(&[30, 90], None), [30, 90]);
    }
}
