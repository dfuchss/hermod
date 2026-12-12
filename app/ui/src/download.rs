//! Downloading a message too large to download by itself, from the reader: in place of the
//! body, its size and a Download button; while it runs, its progress with Cancel. Once it is
//! stored, the reader shows the whole message.

use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use crate::tauri::call;
use crate::transfer::{TransferArgument, new_transfer};
use gloo_timers::future::TimeoutFuture;
use hermod_protocol::TransferProgress;
use leptos::prelude::*;
use serde::Serialize;
use std::cell::Cell;
use std::rc::Rc;

/// How often a running download's progress is asked for.
const POLL_MILLISECONDS: u32 = 250;

/// Loads the open message again (bumped once it is downloaded); provided by the reader.
#[derive(Clone, Copy)]
pub(crate) struct ReaderReload(pub RwSignal<u32>);

#[derive(Serialize)]
struct DownloadArguments {
    id: i64,
    transfer: u64,
}

/// `size` bytes in whole megabytes, rounded up (as the backend counts them).
fn megabytes(size: u64) -> u64 {
    size.div_ceil(1_000_000)
}

/// What a running download shows.
#[derive(Clone, Copy, PartialEq)]
struct Running {
    transfer: u64,
    progress: TransferProgress,
}

/// Asks for the progress of `transfer` until `done` is set.
async fn follow(running: RwSignal<Option<Running>>, transfer: u64, done: Rc<Cell<bool>>) {
    while !done.get() {
        TimeoutFuture::new(POLL_MILLISECONDS).await;
        let progress =
            call::<Option<TransferProgress>>("transfer_progress", TransferArgument { transfer })
                .await;
        if let Ok(Some(progress)) = progress
            && !done.get()
        {
            running.try_set(Some(Running { transfer, progress }));
        }
    }
}

/// The message `id` (of `account`, `size` bytes on the server) is not downloaded: says so and
/// downloads it on request.
#[component]
pub(crate) fn DownloadByHand(id: i64, account: String, size: u64) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let reload = expect_context::<ReaderReload>();
    let running = RwSignal::new(None::<Running>);
    let cancelling = RwSignal::new(false);
    let shown = megabytes(size);
    let start = move |_| {
        let transfer = new_transfer();
        let done = Rc::new(Cell::new(false));
        cancelling.set(false);
        running.set(Some(Running {
            transfer,
            progress: TransferProgress {
                done: 0,
                total: size,
                messages: 0,
            },
        }));
        leptos::task::spawn_local(follow(running, transfer, Rc::clone(&done)));
        let account = account.clone();
        leptos::task::spawn_local(async move {
            let result = call::<()>("download_message", DownloadArguments { id, transfer }).await;
            done.set(true);
            running.try_set(None);
            match result {
                Ok(()) => {
                    ui.changed_locally(account);
                    reload.0.try_update(|revision| *revision += 1);
                }
                Err(_) if cancelling.try_get_untracked() == Some(true) => {
                    ui.notify(NoticeKind::Info, "Download cancelled.");
                }
                Err(error) => ui.error(&error),
            }
        });
    };
    view! {
        <section class="download-by-hand" aria-label="Not downloaded">
            <div class="download-icon" aria-hidden="true"><Icon icon=icondata::LuCloudDownload /></div>
            <div class="download-text">
                <h3>"Not downloaded"</h3>
                <p>
                    {format!("This message is {shown} MB, too large to download by itself. It stays on the server until you download it.")}
                </p>
                <Show
                    when=move || running.with(Option::is_none)
                    fallback=move || view! { <DownloadProgress running cancelling /> }
                >
                    <button type="button" class="primary" on:click=start.clone()>
                        <Icon icon=icondata::LuDownload />
                        {format!("Download ({shown} MB)")}
                    </button>
                </Show>
            </div>
        </section>
    }
}

/// A running download: how far it is, and Cancel.
#[component]
fn DownloadProgress(
    running: RwSignal<Option<Running>>,
    cancelling: RwSignal<bool>,
) -> impl IntoView {
    let progress = move || {
        running
            .get()
            .map_or_else(TransferProgress::default, |running| running.progress)
    };
    let cancel = move |_| {
        let Some(Running { transfer, .. }) = running.get_untracked() else {
            return;
        };
        cancelling.set(true);
        leptos::task::spawn_local(async move {
            let _ = call::<()>("cancel_transfer", TransferArgument { transfer }).await;
        });
    };
    view! {
        <div class="download-running" aria-busy="true">
            <progress
                class="transfer-progress"
                aria-label="Download progress"
                max=move || progress().total.max(1).to_string()
                value=move || progress().done.to_string()
            ></progress>
            // Not a live region: it changes four times a second; the bar has the value.
            <span class="hint">
                {move || {
                    let progress = progress();
                    format!(
                        "{} of {}",
                        bytesize::ByteSize::b(progress.done).display().si(),
                        bytesize::ByteSize::b(progress.total).display().si(),
                    )
                }}
            </span>
            <button type="button" disabled=move || cancelling.get() on:click=cancel>
                {move || if cancelling.get() { "Cancelling…" } else { "Cancel" }}
            </button>
        </div>
    }
}
