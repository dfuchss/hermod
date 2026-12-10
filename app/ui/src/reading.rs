//! The reader's attachments (open, save, save all) and the remembered choice to open a
//! sender's mail as HTML. The files never come to the page: the backend saves or opens them.

use crate::format;
use crate::state::Ui;
use crate::tauri::call;
use hermod_protocol::{AttachmentSummary, HtmlPreference, HtmlScope};
use leptos::prelude::*;
use leptos_icons::Icon;
use serde::Serialize;

#[derive(Clone, Copy, Serialize)]
struct PartArguments {
    id: i64,
    part: u32,
}

#[derive(Serialize)]
struct IdArgument {
    id: i64,
}

#[derive(Serialize)]
struct SenderArgument<'a> {
    sender: &'a str,
}

#[derive(Serialize)]
struct PreferenceArguments<'a> {
    sender: &'a str,
    scope: HtmlScope,
    show: Option<bool>,
}

/// The remembered HTML choices for mail from `sender`.
pub(crate) async fn html_preference(sender: &str) -> Result<HtmlPreference, String> {
    call("html_preference", SenderArgument { sender }).await
}

async fn set_html_preference(
    sender: &str,
    scope: HtmlScope,
    show: Option<bool>,
) -> Result<(), String> {
    call(
        "set_html_preference",
        PreferenceArguments {
            sender,
            scope,
            show,
        },
    )
    .await
}

/// The files of the open message as chips: a click opens one with the system's app (the
/// backend refuses programs and offers to save them), the download button saves it, and
/// "Save all" saves every file into a folder.
#[component]
pub(crate) fn Attachments(message: i64, attachments: Vec<AttachmentSummary>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let count = attachments.len();
    let total: usize = attachments.iter().map(|attachment| attachment.size).sum();
    let summary = format!(
        "{count} {} · {}",
        if count == 1 {
            "attachment"
        } else {
            "attachments"
        },
        format::size(total)
    );
    let save_all = move |_| {
        leptos::task::spawn_local(async move {
            ui.report(call::<usize>("save_all_attachments", IdArgument { id: message }).await);
        });
    };
    (count > 0).then(|| {
        view! {
            <section class="attachments-panel" aria-label="Attachments">
                <div class="attachments-header">
                    <Icon icon=icondata::LuPaperclip />
                    <span class="attachments-summary">{summary}</span>
                    {(count > 1)
                        .then(|| {
                            view! {
                                <button class="ghost small save-all" on:click=save_all>
                                    <Icon icon=icondata::LuFolderDown />
                                    "Save all"
                                </button>
                            }
                        })}
                </div>
                <ul class="attachments">
                    {attachments
                        .into_iter()
                        .map(|attachment| view! { <AttachmentChip message attachment /> })
                        .collect_view()}
                </ul>
            </section>
        }
    })
}

#[component]
fn AttachmentChip(message: i64, attachment: AttachmentSummary) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let name = attachment
        .filename
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| "(unnamed)".to_owned());
    let icon = file_icon(&attachment.mime_type, &name);
    let arguments = PartArguments {
        id: message,
        part: attachment.part,
    };
    let busy = RwSignal::new(false);
    let run = move |command: &'static str| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        leptos::task::spawn_local(async move {
            ui.report(call::<bool>(command, arguments).await);
            busy.set(false);
        });
    };
    let details = format!("Open {name} · {}", attachment.mime_type);
    let save_label = format!("Save {name}");
    view! {
        <li class="attachment-chip" class:busy=move || busy.get()>
            <button class="attachment-open" title=details on:click=move |_| run("open_attachment")>
                <span class="file-icon"><Icon icon /></span>
                <span class="file-text">
                    <span class="file-name ellipsis">{name}</span>
                    <span class="file-size">{format::size(attachment.size)}</span>
                </span>
            </button>
            <button
                class="icon-button attachment-save"
                aria-label=save_label
                data-tooltip="Save…"
                on:click=move |_| run("save_attachment")
            >
                <Icon icon=icondata::LuDownload />
            </button>
        </li>
    }
}

/// The icon of a file by its type, or its name's extension for generic types.
fn file_icon(mime_type: &str, name: &str) -> icondata::Icon {
    let extension = name
        .rsplit_once('.')
        .map_or_default(|(_, extension)| extension.to_ascii_lowercase());
    let (kind, subtype) = mime_type.split_once('/').unwrap_or((mime_type, ""));
    match (kind, subtype, extension.as_str()) {
        ("image", _, _) => icondata::LuFileImage,
        ("audio", _, _) => icondata::LuFileAudio,
        ("video", _, _) => icondata::LuFileVideo,
        ("message", _, _) | (_, _, "eml") => icondata::LuMail,
        ("text", "calendar", _) | (_, _, "ics") => icondata::LuCalendar,
        (_, "zip" | "gzip" | "x-tar" | "x-7z-compressed", _) | (_, _, "zip" | "gz" | "7z") => {
            icondata::LuFileArchive
        }
        (_, "vnd.ms-excel" | "csv", _) | (_, _, "xlsx" | "xls" | "csv" | "ods") => {
            icondata::LuFileSpreadsheet
        }
        (_, _, "gpx" | "kml" | "geojson") => icondata::LuMap,
        ("text", _, _) | (_, "pdf", _) | (_, _, "pdf" | "doc" | "docx" | "odt" | "md") => {
            icondata::LuFileText
        }
        _ => icondata::LuFile,
    }
}

/// The menu next to the Text/HTML switch: remember to open mail from the sender, from its
/// domain or all mail as HTML (still sanitised, remote content still blocked). Checking one
/// shows this message as HTML at once.
#[component]
pub(crate) fn HtmlChoice(
    sender: Option<String>,
    preference: RwSignal<HtmlPreference>,
    show_html: RwSignal<bool>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let sender = StoredValue::new(sender.unwrap_or_default());
    let domain = sender.with_value(|sender| {
        sender
            .rsplit_once('@')
            .map(|(_, domain)| domain.to_owned())
            .filter(|domain| !domain.is_empty())
    });
    let toggle = move |scope: HtmlScope, checked: bool| {
        let show = checked.then_some(true);
        preference.update(|preference| match scope {
            HtmlScope::Sender => preference.sender = show,
            HtmlScope::Domain => preference.domain = show,
            HtmlScope::All => preference.all = show,
        });
        if checked {
            show_html.set(true);
        }
        leptos::task::spawn_local(async move {
            let sender = sender.get_value();
            ui.report(set_html_preference(&sender, scope, show).await);
        });
    };
    let option = move |scope: HtmlScope, label: String| {
        let checked = move || {
            preference.with(|preference| match scope {
                HtmlScope::Sender => preference.sender,
                HtmlScope::Domain => preference.domain,
                HtmlScope::All => preference.all,
            }) == Some(true)
        };
        view! {
            <label class="html-choice-option">
                <input
                    type="checkbox"
                    prop:checked=checked
                    on:change=move |event| toggle(scope, event_target_checked(&event))
                />
                <span class="ellipsis">{label}</span>
            </label>
        }
    };
    let has_sender = sender.with_value(|sender| sender.contains('@'));
    view! {
        <details class="html-choice">
            <summary class="icon-button" aria-label="Remember the HTML choice" data-tooltip="Remember…">
                <Icon icon=icondata::LuPin />
            </summary>
            <div class="html-choice-menu" role="group" aria-label="Always show as HTML">
                <p class="html-choice-title">"Always show as HTML"</p>
                {has_sender
                    .then(|| option(HtmlScope::Sender, format!("Mail from {}", sender.get_value())))}
                {domain.map(|domain| option(HtmlScope::Domain, format!("Mail from anyone at {domain}")))}
                {option(HtmlScope::All, "All mail".to_owned())}
                <p class="html-choice-note">"Remote images stay blocked until you load them."</p>
            </div>
        </details>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_get_an_icon_by_type_or_extension() {
        assert_eq!(file_icon("image/png", "a.png"), icondata::LuFileImage);
        assert_eq!(file_icon("application/pdf", "a.pdf"), icondata::LuFileText);
        assert_eq!(
            file_icon("application/octet-stream", "routes.gpx"),
            icondata::LuMap
        );
        assert_eq!(file_icon("application/zip", "a"), icondata::LuFileArchive);
        assert_eq!(file_icon("message/rfc822", "a"), icondata::LuMail);
        assert_eq!(
            file_icon("application/octet-stream", "a.bin"),
            icondata::LuFile
        );
    }
}
